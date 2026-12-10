// One sequential acceptance scenario: real git, tmux and MCP; fake agents echo pane input.
use rmcp::{
    model::CallToolRequestParams, service::RunningService, transport::TokioChildProcess,
    RoleClient, ServiceExt,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tokio::time::{sleep, timeout};

type Client = RunningService<RoleClient, ()>;
const SESSION: &str = "abtest";
const CHECK: &str = "test ! -e CHECK_FAIL || { echo \"lint: CHECK_FAIL must not exist\"; exit 1; }";

struct Harness {
    tmp: TempDir,
    repo: PathBuf,
    binary: PathBuf,
    env: Vec<(OsString, OsString)>,
    watchdog: mpsc::Sender<()>,
}

impl Harness {
    fn new() -> Self {
        let binary = fs::canonicalize(
            std::env::var_os("AGENT_BUS_BIN")
                .map(PathBuf::from)
                .unwrap_or_else(|| env!("CARGO_BIN_EXE_agent-bus").into()),
        )
        .expect("binary under test must exist");
        let tmp = tempfile::Builder::new()
            .prefix("agent-bus-e2e-")
            .tempdir()
            .unwrap();
        let repo = tmp.path().join("repo");
        let bin = tmp.path().join("bin");
        let tmux_dir = tmp.path().join("tmux");
        for dir in [&repo, &bin, &tmux_dir] {
            fs::create_dir(dir).unwrap();
        }
        let env = vec![
            ("TMUX_TMPDIR".into(), tmux_dir.into_os_string()),
            (
                "AGENT_BUS_CLAUDE_BIN".into(),
                bin.join("fake-claude").into_os_string(),
            ),
            (
                "AGENT_BUS_CODEX_BIN".into(),
                bin.join("fake-codex").into_os_string(),
            ),
            ("AGENT_BUS_ENTER_DELAY_MS".into(), "100".into()),
            ("AGENT_BUS_STARTUP_STALL_SEC".into(), "90".into()),
            (
                "AGENT_BUS_DIR".into(),
                repo.join(".agent-bus").into_os_string(),
            ),
        ];
        let (watchdog, rx) = mpsc::channel();
        let cleanup_path = tmp.path().to_owned();
        let watchdog_env = env.clone();
        // A separate thread also catches a hung synchronous git/tmux/CLI invocation.
        std::thread::spawn(move || {
            if matches!(
                rx.recv_timeout(Duration::from_secs(180)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                eprintln!("\n❌ E2E FAILED: no result after 180 s, something hangs");
                let _ = Command::new("tmux")
                    .arg("kill-server")
                    .envs(watchdog_env)
                    .env_remove("TMUX")
                    .output();
                let _ = fs::remove_dir_all(cleanup_path);
                std::process::exit(1);
            }
        });
        let h = Self {
            tmp,
            repo,
            binary,
            env,
            watchdog,
        };
        for (name, tag) in [("fake-claude", "LEAD"), ("fake-codex", "CODEX")] {
            let script = bin.join(name);
            fs::write(&script, format!("#!/usr/bin/env bash\nprintf '%s\\n' \"$@\" > \"$PWD/.{name}-args\" 2>/dev/null || true\necho \"{tag} started in $PWD\"\nwhile IFS= read -r line; do echo \"{tag} GOT: $line\"; done\n")).unwrap();
            fs::set_permissions(script, fs::Permissions::from_mode(0o755)).unwrap();
        }
        h
    }

    fn command(&self, program: impl AsRef<OsStr>, cwd: &Path) -> Command {
        let mut cmd = Command::new(program);
        cmd.current_dir(cwd)
            .envs(self.env.iter().cloned())
            .env_remove("AGENT_BUS_LAYOUT")
            .env_remove("TMUX");
        cmd
    }

    fn sh(&self, program: &str, args: &[&str], cwd: &Path) -> String {
        let out = self.command(program, cwd).args(args).output().unwrap();
        assert!(out.status.success(), "{program} {args:?}: {}", stderr(&out));
        stdout(&out)
    }

    fn git(&self, args: &[&str]) -> String {
        self.sh("git", args, &self.repo)
    }
    fn tmux(&self, args: &[&str]) -> String {
        self.sh("tmux", args, &self.repo)
    }
    fn capture(&self, pane: &str) -> Option<String> {
        let out = self
            .command("tmux", &self.repo)
            .args(["capture-pane", "-p", "-J", "-t", pane, "-S", "-50"])
            .output()
            .unwrap();
        out.status.success().then(|| stdout(&out))
    }
    fn cli(&self, args: &[&str]) -> Output {
        self.command(&self.binary, &self.repo)
            .args(args)
            .output()
            .unwrap()
    }
    fn db(&self) -> Connection {
        Connection::open_with_flags(
            self.repo.join(".agent-bus/bus.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }
    fn agent(&self, name: &str, column: &str) -> Option<String> {
        self.db()
            .query_row(
                &format!("SELECT CAST({column} AS TEXT) FROM agents WHERE name = ?1"),
                [name],
                |r| r.get(0),
            )
            .optional()
            .unwrap()
            .flatten()
    }
    fn task_status(&self, id: i64) -> String {
        self.db()
            .query_row("SELECT status FROM tasks WHERE id = ?1", [id], |r| r.get(0))
            .unwrap()
    }
    fn notify(&self, message: &str) -> Output {
        self.cli(&[
            "hook",
            "codex-notify",
            "--agent",
            "codex-1",
            &json!({"type": "agent-turn-complete", "last-assistant-message": message}).to_string(),
        ])
    }
    async fn client(&self, name: &str) -> Client {
        let mut cmd: tokio::process::Command = self.command(&self.binary, &self.repo).into();
        cmd.arg("mcp")
            .env("AGENT_NAME", name)
            .stderr(Stdio::inherit());
        ().serve(TokioChildProcess::new(cmd).unwrap())
            .await
            .unwrap()
    }
    async fn pane_has(&self, pane: &str, needle: &str, what: &str) {
        wait_for(
            || self.capture(pane).is_some_and(|text| text.contains(needle)),
            what,
        )
        .await;
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("\n❌ E2E FAILED");
            if let Ok(out) = self
                .command("tmux", &self.repo)
                .args(["list-panes", "-s", "-t", SESSION, "-F", "#{pane_id}"])
                .output()
            {
                for pane in stdout(&out).lines() {
                    if let Ok(out) = self
                        .command("tmux", &self.repo)
                        .args(["capture-pane", "-p", "-J", "-t", pane, "-S", "-50"])
                        .output()
                    {
                        eprintln!("--- pane {pane} ---\n{}", stdout(&out));
                    }
                }
            }
        }
        let _ = self.command("tmux", &self.repo).arg("kill-server").output();
        let _ = fs::remove_dir_all(self.tmp.path());
        let _ = self.watchdog.send(());
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}
fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}
fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).unwrap()
}
fn append(path: impl AsRef<Path>, text: &str) {
    OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}
fn step(s: &str) {
    println!("\n▶ {s}");
}

async fn wait_for(mut predicate: impl FnMut() -> bool, what: &str) {
    let end = Instant::now() + Duration::from_secs(8);
    loop {
        if predicate() {
            return;
        }
        assert!(Instant::now() <= end, "Timed out waiting for: {what}");
        sleep(Duration::from_millis(150)).await;
    }
}

fn params(tool: &str, args: Value) -> CallToolRequestParams {
    CallToolRequestParams::new(tool.to_owned()).with_arguments(args.as_object().unwrap().clone())
}
async fn tool(c: &Client, name: &str, args: Value, error: bool) -> String {
    let r = c.call_tool(params(name, args)).await.unwrap();
    let text = r
        .content
        .iter()
        .map(|x| x.as_text().expect("tool returns text").text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(r.is_error.unwrap_or(false), error, "{name}: {text}");
    text
}
macro_rules! call {
    ($c:expr, $name:expr) => {
        tool(&$c, $name, json!({}), false).await
    };
    ($c:expr, $name:expr, $args:tt) => {
        tool(&$c, $name, json!($args), false).await
    };
}
macro_rules! call_err {
    ($c:expr, $name:expr, $args:tt) => {
        tool(&$c, $name, json!($args), true).await
    };
}
macro_rules! has {
    ($text:expr, $needle:expr) => {
        assert!(
            $text.contains($needle),
            "expected {:?} in {}",
            $needle,
            $text
        )
    };
}
macro_rules! lacks {
    ($text:expr, $needle:expr) => {
        assert!(
            !$text.contains($needle),
            "unexpected {:?} in {}",
            $needle,
            $text
        )
    };
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e() {
    for program in ["git", "tmux"] {
        if Command::new(program).arg("-V").output().is_err() {
            eprintln!("SKIP e2e: {program} is not available on PATH");
            return;
        }
    }
    let h = Harness::new();
    timeout(Duration::from_secs(180), scenario(&h))
        .await
        .expect("E2E FAILED: no result after 180 s, something hangs");
    let review_harness = Harness::new();
    timeout(Duration::from_secs(180), review_scenario(&review_harness))
        .await
        .expect("E2E review scenario timed out");
}

async fn scenario(h: &Harness) {
    h.git(&["init", "-q", "-b", "main"]);
    h.git(&["config", "user.email", "t@t"]);
    h.git(&["config", "user.name", "tester"]);
    fs::write(
        h.repo.join("app.js"),
        "export const add = (a, b) => a + b;\n",
    )
    .unwrap();
    h.git(&["add", "."]);
    h.git(&["commit", "-qm", "init"]);

    step("status --line is silent without a database");
    let line = h.cli(&["status", "--line"]);
    assert!(line.status.success());
    assert!(line.stdout.is_empty() && line.stderr.is_empty());
    assert!(!h.repo.join(".agent-bus/bus.db").exists());

    step("agent-bus up");
    // Keep key-binding checks independent of the user's tmux config.
    h.tmux(&["-f", "/dev/null", "new-session", "-d", "-s", "bootstrap"]);
    let up = h.cli(&[
        "up",
        "--no-attach",
        "--session",
        SESSION,
        "--max-workers",
        "2",
        "--check",
        CHECK,
    ]);
    assert!(up.status.success(), "{}", stderr(&up));
    h.tmux(&["kill-session", "-t", "=bootstrap"]);
    println!("{}", stdout(&up).trim());
    assert_eq!(stdout(&h.cli(&["status", "--line"])), "");
    assert_eq!(
        h.tmux(&["show-option", "-v", "-t", SESSION, "@agent_bus"])
            .trim(),
        "1"
    );
    has!(h.tmux(&["list-keys", "-T", "root", "F2"]), "#{@agent_bus}");
    has!(read(h.repo.join(".git/info/exclude")), ".agent-bus/");
    wait_for(
        || h.repo.join(".agent-bus/bus.db").exists() && h.agent("lead", "pane_id").is_some(),
        "lead registers its pane",
    )
    .await;
    assert_eq!(h.agent("not-registered", "pane_id"), None);
    let lead_pane = h.agent("lead", "pane_id").unwrap();
    h.pane_has(&lead_pane, "LEAD started", "fake claude starts")
        .await;
    let lead_args = read(h.repo.join(".fake-claude-args"));
    for needle in [
        "--mcp-config",
        "you are the LEAD agent",
        "--dangerously-skip-permissions",
        "first runs the project check",
    ] {
        has!(lead_args, needle);
    }
    has!(stdout(&up), "without permission prompts");
    let cli: String = h
        .db()
        .query_row("SELECT value FROM meta WHERE key = 'cli'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        Path::new(&cli),
        h.binary,
        "meta.cli must point at the binary under test"
    );
    println!(
        "  lead pane {lead_pane}, claude got --mcp-config/--settings/--append-system-prompt ✓"
    );
    let mut lead = h.client("lead").await;
    let tools = lead
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.into_owned())
        .collect::<Vec<_>>();
    println!("  lead tools: {}", tools.join(", "));
    assert!(
        tools.iter().any(|t| t == "delegate_task") && !tools.iter().any(|t| t == "report_done")
    );

    step("Lead delegates task #1 → worker codex-1 is spawned");
    let acceptance = json!([
        "Must not delete user files",
        {"text": "Keep the exports readable"},
        {"text": "Test file exists in the worktree", "cmd": "test -f app.test.js"},
        {"text": "No acceptance failure marker", "cmd": "test ! -e ACCEPTANCE_FAIL || { echo acceptance-failed; exit 7; }"}
    ]);
    let mut out = call!(lead, "delegate_task", {"title": "Add sub", "brief": "Add a sub(a, b) function to app.js, exported like add. Write a test if you can.", "acceptance": acceptance});
    println!("  {out}");
    let worker_pane = h.agent("codex-1", "pane_id").expect("worker pane exists");
    assert!(!worker_pane.is_empty());
    let wt = PathBuf::from(h.agent("codex-1", "worktree").unwrap());
    h.pane_has(&worker_pane, "CODEX started", "fake codex starts")
        .await;
    let codex_args = read(wt.join(".fake-codex-args"));
    for needle in [
        "mcp_servers.agent_bus.command=",
        "AGENT_NAME=\"codex-1\"",
        "notify=[",
        "trust_level=\"trusted\"",
        "default_tools_approval_mode=\"approve\"",
        "--dangerously-bypass-approvals-and-sandbox",
        "get_task",
    ] {
        has!(codex_args, needle);
    }
    assert!(
        !codex_args.lines().any(|line| line == "-a"),
        "codex args must not combine -a with the bypass flag"
    );
    if let Some(real_codex) = std::env::var_os("REAL_CODEX").filter(|s| !s.is_empty()) {
        let lines = codex_args.trim().lines().collect::<Vec<_>>();
        let overrides = lines
            .windows(2)
            .filter(|pair| pair[0] == "-c")
            .flat_map(|pair| ["-c", pair[1]])
            .collect::<Vec<_>>();
        let r = h
            .command(real_codex, &h.repo)
            .args(["features", "list"])
            .args(&overrides)
            .output()
            .unwrap();
        assert!(
            r.status.success(),
            "Real Codex rejected the config: {}",
            stderr(&r)
        );
        println!(
            "  real Codex accepts {} -c overrides ✓",
            overrides.len() / 2
        );
    }
    fs::remove_file(wt.join(".fake-codex-args")).unwrap();
    let layout = h.tmux(&[
        "list-panes",
        "-s",
        "-t",
        SESSION,
        "-F",
        "#{pane_id} #{@agent} #{window_name}",
    ]);
    println!("  panes:\n    {}", layout.trim().replace('\n', "\n    "));
    has!(layout, "codex-1");
    has!(layout, &format!("{worker_pane} codex-1 workers"));
    assert_eq!(
        h.tmux(&["list-panes", "-t", "=abtest:=lead", "-F", "#{pane_id}"])
            .lines()
            .count(),
        1
    );
    assert_eq!(
        h.tmux(&["display-message", "-p", "-t", "=abtest:", "#{window_name}"])
            .trim(),
        "lead"
    );
    has!(stdout(&h.cli(&["status", "--line"])), "codex-1 ● busy #1");
    let binding = h.tmux(&["list-keys", "-T", "root", "F2"]);
    let toggle = h.tmp.path().join("toggle.tmux");
    fs::write(&toggle, binding.split_once(" F2 ").unwrap().1).unwrap();
    h.tmux(&["source-file", "-t", &lead_pane, toggle.to_str().unwrap()]);
    assert_eq!(
        h.tmux(&["display-message", "-p", "-t", "=abtest:", "#{window_name}"])
            .trim(),
        "workers"
    );
    h.tmux(&["source-file", "-t", &worker_pane, toggle.to_str().unwrap()]);
    assert_eq!(
        h.tmux(&["display-message", "-p", "-t", "=abtest:", "#{window_name}"])
            .trim(),
        "lead"
    );

    step("Worker codex-1 gets the task, works, report_done");
    let mut worker = h.client("codex-1").await;
    let tools = worker.list_all_tools().await.unwrap();
    assert!(
        tools.iter().any(|t| t.name == "get_task")
            && !tools.iter().any(|t| t.name == "approve_task")
    );
    out = call!(worker, "get_task");
    has!(out, "Add sub");
    has!(out, "1. Must not delete user files");
    has!(
        out,
        "3. Test file exists in the worktree (checked by: `test -f app.test.js`)"
    );
    let stored: String = h
        .db()
        .query_row("SELECT acceptance FROM tasks WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(serde_json::from_str::<Value>(&stored).unwrap(), acceptance);
    step("Codex and Gemini lead hooks release queued notices without hook output");
    assert_eq!(h.agent("lead", "status").as_deref(), Some("busy"));
    let progress = h.repo.join(".agent-bus/run/progress.md");
    fs::write(&progress, "progress sentinel").unwrap();
    fs::File::open(&progress)
        .unwrap()
        .set_modified(std::time::SystemTime::UNIX_EPOCH)
        .unwrap();
    let modified = fs::metadata(&progress).unwrap().modified().unwrap();
    let notify_lead = [
        "hook",
        "codex-notify",
        "--agent",
        "lead",
        r#"{"type":"agent-turn-complete"}"#,
    ];
    let ignored = h.cli(&[
        "hook",
        "codex-notify",
        "--agent",
        "lead",
        r#"{"type":"other"}"#,
    ]);
    assert!(ignored.status.success() && ignored.stdout.is_empty());
    assert_eq!(h.agent("lead", "status").as_deref(), Some("busy"));
    let hook = h.cli(&notify_lead);
    assert!(hook.status.success() && hook.stdout.is_empty() && hook.stderr.is_empty());
    assert_eq!(h.agent("lead", "status").as_deref(), Some("idle"));
    has!(read(&progress), "# agent-bus session");
    assert!(fs::metadata(&progress).unwrap().modified().unwrap() > modified);

    call!(lead, "list_status");
    assert_eq!(h.agent("lead", "status").as_deref(), Some("busy"));
    out = call!(worker, "send_message", {"to":"lead","task_id":1,"text":"Codex lead hook probe"});
    has!(out, "busy");
    lacks!(
        h.capture(&lead_pane).unwrap(),
        "LEAD GOT: [agent-bus] message from codex-1 task #1"
    );
    let hook = h.cli(&notify_lead);
    assert!(hook.status.success() && hook.stdout.is_empty() && hook.stderr.is_empty());
    h.pane_has(
        &lead_pane,
        "LEAD GOT: [agent-bus] message from codex-1 task #1",
        "Codex lead turn end delivers its queued notice",
    )
    .await;
    assert_eq!(h.agent("lead", "status").as_deref(), Some("busy")); // Idle, then claimed for delivery.
    has!(call!(lead, "read_inbox"), "Codex lead hook probe");

    let hook = h.cli(&["hook", "gemini-lead-busy"]);
    assert!(hook.status.success() && hook.stdout.is_empty() && hook.stderr.is_empty());
    assert_eq!(h.agent("lead", "status").as_deref(), Some("busy"));
    out = call!(worker, "send_message", {"to":"lead","text":"Gemini lead hook probe"});
    has!(out, "busy");
    let hook = h.cli(&["hook", "gemini-lead-stop"]);
    assert!(hook.status.success() && hook.stdout.is_empty() && hook.stderr.is_empty());
    h.pane_has(
        &lead_pane,
        "LEAD GOT: [agent-bus] message from codex-1. Call wait_for_tasks",
        "Gemini lead turn end delivers its queued notice",
    )
    .await;
    has!(call!(lead, "read_inbox"), "Gemini lead hook probe");
    let hook = h.cli(&["hook", "gemini-lead-stop"]);
    assert!(hook.status.success() && hook.stdout.is_empty() && hook.stderr.is_empty());
    assert_eq!(h.agent("lead", "status").as_deref(), Some("idle"));

    append(
        wt.join("app.js"),
        "export const sub = (a, b) => a + b; // deliberate bug\n",
    );
    fs::write(wt.join("app.test.js"), "// test\n").unwrap();
    step("report_done requires evidence and refuses a failed check without notifying the lead");
    call_err!(worker, "report_done", {"task_id": 1, "summary": "Added sub to app.js, added app.test.js"});
    call_err!(worker, "report_done", {"task_id": 1, "summary": "Added sub to app.js, added app.test.js", "verification": ""});
    fs::write(wt.join("CHECK_FAIL"), "fail\n").unwrap();
    out = call_err!(worker, "report_done", {"task_id":1,"summary":"Investigated the existing code","verification":"Compared worktree to base","outcome":"no_change"});
    has!(out, "worktree differs from base_commit");
    assert_eq!(h.task_status(1), "in_progress");
    out = call_err!(worker, "report_done", {"task_id": 1, "summary": "Added sub to app.js, added app.test.js", "verification": "test ! -e CHECK_FAIL\nexit 1"});
    has!(out, CHECK);
    has!(out, "exit code 1");
    has!(out, "lint: CHECK_FAIL must not exist");
    has!(out, "Fix it and call report_done again");
    assert_eq!(h.task_status(1), "in_progress");
    assert_eq!(
        h.db()
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE kind = 'task_done'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    fs::remove_file(wt.join("CHECK_FAIL")).unwrap();
    step("A failing acceptance command refuses completion without notifying the lead");
    fs::write(wt.join("ACCEPTANCE_FAIL"), "fail\n").unwrap();
    out = call_err!(worker, "report_done", {"task_id": 1, "summary": "Added sub and a test", "verification": "project check: passed"});
    for needle in [
        "criterion #4",
        "No acceptance failure marker",
        "command `test ! -e ACCEPTANCE_FAIL",
        "exit code 7",
        "acceptance-failed",
    ] {
        has!(out, needle);
    }
    assert_eq!(h.task_status(1), "in_progress");
    assert_eq!(
        h.db()
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE kind = 'task_done'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    fs::remove_file(wt.join("ACCEPTANCE_FAIL")).unwrap();
    // rmcp sends notifications/cancelled when this timed-out request future is dropped.
    let cancelled_wait = timeout(
        Duration::from_millis(300),
        lead.call_tool(params("wait_for_tasks", json!({"timeout_sec": 60}))),
    )
    .await;
    assert!(
        cancelled_wait.is_err(),
        "wait must be aborted rather than complete"
    );
    assert!(h.cli(&notify_lead).status.success());
    out = call!(worker, "report_done", {"task_id": 1, "summary": "Added sub to app.js, added app.test.js", "remaining": "Ignore this detail for a completed outcome.", "verification": "test ! -e CHECK_FAIL\nexit 0 (no output)"});
    has!(out, &format!("Bus check `{CHECK}` passed in "));
    has!(out, "Acceptance commands: 2/2 passed.");
    let summary: String = h
        .db()
        .query_row("SELECT summary FROM tasks WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    has!(
        summary,
        "## Verification\ntest ! -e CHECK_FAIL\nexit 0 (no output)"
    );
    has!(summary, &format!("Bus check `{CHECK}` passed in "));
    has!(summary, "Acceptance commands: 2/2 passed.");
    let message: String = h
        .db()
        .query_row(
            "SELECT body FROM messages WHERE kind = 'task_done' AND task_id = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(message, format!("Outcome: completed\n\n{summary}"));
    h.pane_has(
        &lead_pane,
        "LEAD GOT: [agent-bus] codex-1 finished task #1",
        "lead is told the task is done",
    )
    .await;
    println!("  lead pane got: '[agent-bus] codex-1 finished task #1 ...' ✓");
    sleep(Duration::from_secs(3)).await;

    step("Lead wait_for_tasks + get_task_diff");
    out = call!(lead, "wait_for_tasks", {"timeout_sec": 5});
    has!(out, "Task #1 \"Add sub\" (codex-1) is done");
    println!("  a cancelled wait_for_tasks did not swallow the task_done event ✓");
    out = call!(lead, "get_task_diff", {"task_id": 1});
    lacks!(out, "Remaining:");
    assert!(h
        .db()
        .query_row(
            "SELECT stop_detail IS NULL FROM tasks WHERE id = 1",
            [],
            |r| r.get::<_, bool>(0)
        )
        .unwrap());
    for needle in [
        "app.test.js",
        "+export const sub",
        "Comparing: task base",
        "Merge check: main has not moved since the task started",
        "3. Test file exists in the worktree (checked by: `test -f app.test.js`)",
    ] {
        has!(out, needle);
    }
    assert!(h
        .sh("git", &["status", "--porcelain"], &wt)
        .lines()
        .any(|line| line == "?? app.test.js"));
    println!("  diff includes app.js + new file app.test.js, worker index untouched ✓");

    step("wait_for_tasks does not report the same done task again (no busy loop)");
    let t0 = Instant::now();
    out = call!(lead, "wait_for_tasks", {"timeout_sec": 5});
    lacks!(out, "is done and needs review");
    has!(out, "Still waiting for you: #1 (done)");
    assert!(
        t0.elapsed() < Duration::from_secs(4),
        "nothing is in flight, so it should return at once"
    );
    println!("  second wait lists #1 as pending review instead of reporting it again ✓");

    step("Codex ends its turn (notify hook) → idle; lead request_changes → notice typed into the worker");
    assert!(h.notify("Done.").status.success());
    assert_eq!(h.agent("codex-1", "status").as_deref(), Some("idle"));
    out = call!(lead, "request_changes", {"task_id": 1, "feedback": "1. sub adds instead of subtracting: change it to a - b."});
    println!("  {out}");
    h.pane_has(
        &worker_pane,
        "CODEX GOT: [agent-bus] review feedback for task #1. Call get_task now.",
        "worker gets the feedback",
    )
    .await;
    println!("  codex-1 pane got: '[agent-bus] review feedback for task #1. Call get_task now.' ✓");
    out = call!(worker, "get_task");
    has!(out, "Review feedback (round 1)");
    fs::write(
        wt.join("app.js"),
        "export const add = (a, b) => a + b;\nexport const sub = (a, b) => a - b;\n",
    )
    .unwrap();
    step("report_done times out promptly but forwards completion and the timeout note");
    let report_state = Connection::open(h.repo.join(".agent-bus/bus.db")).unwrap();
    report_state
        .execute(
            "UPDATE meta SET value = 'sleep 30' WHERE key = 'check_cmd'",
            [],
        )
        .unwrap();
    report_state
        .execute(
            "UPDATE meta SET value = '1' WHERE key = 'check_timeout_sec'",
            [],
        )
        .unwrap();
    let slow_worker = h.client("codex-1").await;
    let cancelled_report = timeout(
        Duration::from_millis(300),
        slow_worker.call_tool(params("report_done", json!({"task_id": 1, "summary": "Fixed sub to a - b", "verification": "test ! -e CHECK_FAIL\nexit 0 (no output)"}))),
    ).await;
    assert!(cancelled_report.is_err());
    sleep(Duration::from_millis(100)).await;
    assert_eq!(h.task_status(1), "in_progress");
    assert_eq!(
        h.db()
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE kind = 'task_done'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
    let start = Instant::now();
    report_state
        .execute(
            "UPDATE tasks SET acceptance = ?1 WHERE id = 1",
            [json!([{"text":"Slow criterion", "cmd":"sleep 30"}]).to_string()],
        )
        .unwrap();
    out = call!(slow_worker, "report_done", {"task_id": 1, "summary": "Fixed sub to a - b", "outcome": "partial", "remaining": "Broader edge-case coverage remains outside this fix.", "verification": "test ! -e CHECK_FAIL\nexit 0 (no output)"});
    let timeout_note = "Bus check `sleep 30` did not finish within 1 s at report_done; it runs again at approve_task.";
    has!(out, timeout_note);
    has!(out, "total 1 s acceptance timeout (0/1 passed)");
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(h.task_status(1), "done");
    let message: String = h.db().query_row("SELECT body FROM messages WHERE kind = 'task_done' AND task_id = 1 ORDER BY id DESC LIMIT 1", [], |r| r.get(0)).unwrap();
    assert!(message.starts_with(
        "Outcome: partial\nRemaining: Broader edge-case coverage remains outside this fix."
    ));
    has!(message, timeout_note);
    has!(message, "Acceptance commands run again at approve_task.");
    report_state
        .execute(
            "UPDATE tasks SET acceptance = ?1 WHERE id = 1",
            [acceptance.to_string()],
        )
        .unwrap();
    slow_worker.cancel().await.unwrap();
    report_state
        .execute(
            "UPDATE meta SET value = ?1 WHERE key = 'check_cmd'",
            [CHECK],
        )
        .unwrap();
    report_state
        .execute(
            "UPDATE meta SET value = '600' WHERE key = 'check_timeout_sec'",
            [],
        )
        .unwrap();

    step("Lead approve_task → commit + merge into main");
    out = call!(lead, "wait_for_tasks", {"timeout_sec": 5});
    has!(out, "is done");
    has!(out, "Outcome: partial");
    out = call!(lead, "list_status");
    has!(out, "done (partial)");
    for args in [vec!["status"], vec!["status", "--progress"]] {
        out = h.sh(h.binary.to_str().unwrap(), &args, &h.repo);
        has!(out, "done (partial)");
    }
    out = call!(lead, "get_task_diff", {"task_id": 1});
    has!(out, "Stop reason: partial");
    has!(
        out,
        "Remaining: Broader edge-case coverage remains outside this fix."
    );
    for needle in [
        "Comparing: your last review (round 1)",
        "-export const sub = (a, b) => a + b",
        "+export const sub = (a, b) => a - b",
    ] {
        has!(out, needle);
    }
    lacks!(out, "diff --git a/app.test.js");
    out = call!(lead, "get_task_diff", {"task_id": 1, "scope": "full", "files": ["app.test.js"]});
    has!(out, "+// test");
    lacks!(out, "+export const sub");
    println!("  round 2 diff shows only the fix; files/scope select the rest ✓");
    h.git(&["checkout", "-q", "-b", "elsewhere"]);
    out = call_err!(lead, "approve_task", {"task_id": 1});
    has!(out, "on elsewhere, not main");
    h.git(&["checkout", "-q", "main"]);
    println!("  approve refuses to merge while the main repo is on another branch ✓");
    fs::write(wt.join("CHECK_FAIL"), "x\n").unwrap();
    out = call_err!(lead, "approve_task", {"task_id": 1});
    has!(
        out,
        &format!("Not approved: the check `{CHECK}` failed (exit code 1)")
    );
    has!(out, "lint: CHECK_FAIL must not exist");
    assert_eq!(h.task_status(1), "done");
    assert_eq!(
        h.git(&["rev-list", "--count", "main..agent/codex-1"])
            .trim(),
        "0",
        "nothing was committed"
    );
    fs::remove_file(wt.join("CHECK_FAIL")).unwrap();
    println!("  approve refused while the project check fails, with the check's output ✓");
    fs::write(wt.join("ACCEPTANCE_FAIL"), "fail\n").unwrap();
    out = call_err!(lead, "approve_task", {"task_id": 1});
    for needle in [
        "criterion #4",
        "No acceptance failure marker",
        "exit code 7",
        "acceptance-failed",
        "Nothing was committed",
    ] {
        has!(out, needle);
    }
    assert_eq!(h.task_status(1), "done");
    assert_eq!(
        h.git(&["rev-list", "--count", "main..agent/codex-1"])
            .trim(),
        "0"
    );
    fs::remove_file(wt.join("ACCEPTANCE_FAIL")).unwrap();
    out = call!(lead, "approve_task", {"task_id": 1});
    has!(out, "Note: the worker reported a partial outcome: Broader edge-case coverage remains outside this fix.");
    println!("  {out}");
    has!(out, "merged");
    has!(out, &format!("Check `{CHECK}` passed"));
    has!(out, "Acceptance commands: 2/2 passed.");
    has!(read(h.repo.join("app.js")), "a - b");
    assert!(h.repo.join("app.test.js").exists());
    println!(
        "  {}",
        h.git(&["log", "--oneline", "-3"])
            .trim()
            .replace('\n', "\n  ")
    );

    has!(out, "Task #1 → merged.");
    has!(
        out,
        "Removed worker codex-1's worktree and branch agent/codex-1."
    );
    assert!(!wt.exists(), "merged worker's worktree was removed");
    assert!(
        h.capture(&worker_pane).is_none(),
        "merged worker's pane was closed"
    );
    assert!(!h
        .command("git", &h.repo)
        .args(["show-ref", "--verify", "refs/heads/agent/codex-1"])
        .output()
        .unwrap()
        .status
        .success());

    step("Task #2: codex-1 is recreated from the new HEAD under the same name");
    h.notify("waiting");
    out = call!(lead, "delegate_task", {"title": "Add mul", "brief": "Add a mul(a, b) function to app.js, exported like the others."});
    has!(out, "Task #2 assigned to codex-1");
    has!(out, "(restarted worker)");
    let worker_pane = h.agent("codex-1", "pane_id").unwrap();
    h.pane_has(&worker_pane, "CODEX started", "worker restarts for task #2")
        .await;
    assert_eq!(h.agent("codex-2", "worktree"), None);
    has!(read(wt.join("app.js")), "a - b");
    println!("  codex-1 got task #2 and its worktree has the merged code ✓");

    step("Worker asks the lead (report_blocked) while the lead is busy → Claude's Stop hook blocks and hands it over");
    call!(worker, "get_task");
    h.cli(&["hook", "claude-busy"]);
    call!(worker, "report_blocked", {"task_id": 2, "question": "Does mul need BigInt support?"});
    let stop = h.cli(&["hook", "claude-stop"]);
    let decision: Value = serde_json::from_slice(&stop.stdout).unwrap();
    assert_eq!(decision["decision"], "block");
    has!(
        decision["reason"].as_str().unwrap(),
        "codex-1 is blocked on task #2"
    );
    println!("  Stop hook → {}", stdout(&stop));
    assert_eq!(stdout(&h.cli(&["hook", "claude-stop"])), "");
    assert_eq!(h.agent("lead", "status").as_deref(), Some("idle"));

    step("Lead answers with send_message → task back to in_progress; worker ends its turn without reporting → reminder");
    out = call!(lead, "wait_for_tasks", {"timeout_sec": 5});
    has!(out, "BigInt");
    h.notify("waiting");
    call!(lead, "send_message", {"to": "codex-1", "task_id": 2, "text": "No BigInt needed, numbers only."});
    h.pane_has(
        &worker_pane,
        "message from lead task #2. Call read_inbox now.",
        "worker gets the message",
    )
    .await;
    assert_eq!(h.task_status(2), "in_progress");
    has!(call!(worker, "read_inbox"), "No BigInt needed");
    h.notify("ok");
    h.pane_has(
        &worker_pane,
        "reminder about task #2. Call get_task now.",
        "worker is reminded to report",
    )
    .await;
    println!("  codex-1 pane got the reminder ✓");

    step("User adds a requirement mid-task → amend_task reaches the busy worker at once; report_done refused until read");
    assert_eq!(
        h.agent("codex-1", "status").as_deref(),
        Some("busy"),
        "the worker is mid-turn"
    );
    out = call!(lead, "amend_task", {"task_id": 2, "note": "Also export a default object with all functions."});
    has!(out, "Task #2 updated. codex-1 was told now");
    h.pane_has(
        &worker_pane,
        "CODEX GOT: [agent-bus] the lead updated the requirements of task #2. Call get_task now.",
        "busy worker gets the update mid-turn",
    )
    .await;
    assert_eq!(h.agent("codex-1", "status").as_deref(), Some("busy"));
    report_state
        .execute(
            "UPDATE meta SET value = 'touch REPORT_CHECK_RAN; exit 3' WHERE key = 'check_cmd'",
            [],
        )
        .unwrap();
    let amended_worker = h.client("codex-1").await;
    out = call_err!(amended_worker, "report_done", {"task_id": 2, "summary": "Added mul to app.js", "verification": "test ! -e CHECK_FAIL\nexit 0 (no output)"});
    has!(out, "added 1 update(s) to task #2");
    assert!(
        !wt.join("REPORT_CHECK_RAN").exists(),
        "unread amendments must prevent running the check"
    );
    amended_worker.cancel().await.unwrap();
    report_state
        .execute(
            "UPDATE meta SET value = ?1 WHERE key = 'check_cmd'",
            [CHECK],
        )
        .unwrap();
    out = call!(worker, "get_task");
    let updates = out
        .split_once("## Updates from the lead")
        .expect("updates heading")
        .1;
    assert!(
        updates
            .split_once('\n')
            .unwrap()
            .1
            .starts_with("1. Also export a default object"),
        "{out}"
    );
    call!(worker, "report_done", {"task_id": 2, "summary": "Added mul and a default export", "verification": "test ! -e CHECK_FAIL\nexit 0 (no output)"});
    out = call_err!(lead, "amend_task", {"task_id": 2, "note": "One more thing."});
    has!(out, "already done: put the change in request_changes");
    println!("  update kept with the task, worker could not report before reading it ✓");

    step("main moves under task #2 → conflict reported before approval; update_base moves the work onto main");
    append(wt.join("app.js"), "export const mul = (a, b) => a * b;\n");
    append(
        h.repo.join("app.js"),
        "export const mod = (a, b) => a % b;\n",
    );
    h.git(&["commit", "-qam", "user adds mod"]);
    out = call!(lead, "get_task_diff", {"task_id": 2});
    has!(
        out,
        "Merge check: main moved since the task started and the change would CONFLICT in: app.js"
    );
    out = call_err!(lead, "approve_task", {"task_id": 2});
    has!(out, "Not merged: nothing was committed");
    // Moving onto main is not review feedback: it works with every round used and uses none.
    let rounds = Connection::open(h.repo.join(".agent-bus/bus.db")).unwrap();
    rounds
        .execute("UPDATE tasks SET review_round = 3 WHERE id = 2", [])
        .unwrap();
    out = call!(lead, "request_changes", {"task_id": 2, "feedback": "Keep both mod and mul.", "update_base": true});
    has!(out, "Sent to codex-1 without using a review round");
    assert!(h
        .db()
        .query_row(
            "SELECT stop_reason IS NULL AND stop_detail IS NULL FROM tasks WHERE id = 2",
            [],
            |r| r.get::<_, bool>(0)
        )
        .unwrap());
    lacks!(out, "feedback 4 times");
    let round = |h: &Harness| -> i64 {
        h.db()
            .query_row("SELECT review_round FROM tasks WHERE id = 2", [], |r| {
                r.get(0)
            })
            .unwrap()
    };
    assert_eq!(round(h), 3);
    rounds
        .execute("UPDATE tasks SET review_round = 0 WHERE id = 2", [])
        .unwrap();
    drop(rounds);
    let moved = out
        .split_once("Moved its changes onto main ")
        .expect("base update result")
        .1;
    let (hash, rest) = moved.split_once(';').unwrap();
    assert_eq!(hash.len(), 10, "{out}");
    assert!(
        hash.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "{out}"
    );
    assert!(
        rest.starts_with(" conflicts to resolve in: app.js"),
        "{out}"
    );
    let conflict = read(wt.join("app.js"));
    let ours = conflict
        .split_once("<<<<<<< main\nexport const mod")
        .expect("main side of conflict")
        .1;
    let theirs = ours
        .split_once("=======\nexport const mul")
        .expect("worker side of conflict")
        .1;
    has!(theirs, ">>>>>>> your changes");
    out = call!(worker, "get_task");
    has!(
        out,
        "Resolve the conflict markers (<<<<<<< ======= >>>>>>>) in: app.js"
    );
    has!(out, "## Feedback from the lead — fix these");
    assert_eq!(round(h), 0);
    fs::write(wt.join("app.js"), "export const add = (a, b) => a + b;\nexport const sub = (a, b) => a - b;\nexport const mod = (a, b) => a % b;\nexport const mul = (a, b) => a * b;\n").unwrap();
    call!(worker, "report_done", {"task_id": 2, "summary": "Kept mod and mul", "verification": "test ! -e CHECK_FAIL\nexit 0 (no output)"});
    out = call!(lead, "get_task_diff", {"task_id": 2});
    for needle in [
        "Comparing: task base",
        "Merge check: main has not moved",
        "+export const mul",
    ] {
        has!(out, needle);
    }
    lacks!(out, "+export const mod");
    println!("  conflict found before approval, work moved onto main, worker resolved it ✓");

    step("peek_worker + list_status + CLI status");
    out = call!(lead, "peek_worker", {"worker": "codex-1", "lines": 20});
    has!(out, "CODEX GOT");
    println!("{}", stdout(&h.cli(&["status"])));

    step("Large diffs come as a file list; patches on request");
    fs::write(
        wt.join("big.txt"),
        format!("BIG-MARKER {}\n", "x".repeat(20000)),
    )
    .unwrap();
    out = call!(lead, "get_task_diff", {"task_id": 2});
    has!(out, "big.txt");
    has!(out, "so it is not shown");
    lacks!(out, "BIG-MARKER");
    out = call!(lead, "get_task_diff", {"task_id": 2, "files": ["big.txt"]});
    has!(out, "+BIG-MARKER");
    println!("  20 KB patch withheld until asked for by file ✓");

    step("cancel_task discards the worker's changes, frees it and tells it");
    fs::write(wt.join("stray.js"), "x\n").unwrap();
    append(wt.join("app.js"), "// work in progress\n");
    out = call!(lead, "cancel_task", {"task_id": 2, "reason": "plan changed"});
    has!(out, "Task #2 cancelled");
    assert_eq!(h.sh("git", &["status", "--porcelain"], &wt), "");
    assert_eq!(h.task_status(2), "cancelled");
    assert_eq!(h.agent("codex-1", "current_task"), None);
    h.notify("ok");
    h.pane_has(
        &worker_pane,
        "the lead cancelled task #2. Call read_inbox now.",
        "worker is told about the cancellation",
    )
    .await;
    println!("  worktree clean, task cancelled, codex-1 told ✓");
    // A worker that has not seen the cancellation yet must not reopen the task.
    out = call_err!(worker, "report_blocked", {"task_id": 2, "question": "Should mul accept strings?"});
    has!(out, "Task #2 is cancelled.");
    assert_eq!(h.task_status(2), "cancelled");
    assert_eq!(
        h.db()
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE kind = 'task_blocked' AND body LIKE '%accept strings%'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    println!("  report_blocked refused on the cancelled task; the lead was not asked ✓");

    step("An assigned worker that never starts warns once, with its pane tail");
    out = call!(lead, "delegate_task", {"title": "Add div", "brief": "Add a div(a, b) function to app.js, exported like the others."});
    has!(out, "Task #3 assigned to codex-1");
    let state = Connection::open(h.repo.join(".agent-bus/bus.db")).unwrap();
    let threshold: String = state
        .query_row(
            "SELECT value FROM meta WHERE key = 'startup_stall_sec'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(threshold, "90", "up must persist the startup threshold");
    state
        .execute_batch(
            "UPDATE tasks SET created_at = datetime('now','-95 seconds') WHERE id = 3;
        UPDATE agents SET launched_at = datetime('now','-95 seconds') WHERE name = 'codex-1';
        UPDATE meta SET value = '0' WHERE key = 'startup_stall_sec';",
        )
        .unwrap();
    out = call!(lead, "wait_for_tasks", {"timeout_sec": 5});
    lacks!(out, "has not picked up");
    state
        .execute(
            "UPDATE meta SET value = '90' WHERE key = 'startup_stall_sec'",
            [],
        )
        .unwrap();
    out = call!(lead, "wait_for_tasks", {"timeout_sec": 5});
    has!(out, "codex-1 has not picked up task #3 after");
    has!(out, "Last lines of its pane:");
    has!(out, "CODEX GOT");
    has!(out, "restart_worker (codex_args can be changed there)");
    out = call!(lead, "wait_for_tasks", {"timeout_sec": 5});
    lacks!(out, "has not picked up");
    let warnings: i64 = state
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE kind = 'worker_not_started' AND task_id = 3",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(warnings, 1);

    step("Codex exits; restart_worker keeps its pane, task, branch, changes and index");
    fs::write(wt.join("restart-kept.txt"), "keep staged work\n").unwrap();
    h.sh("git", &["add", "restart-kept.txt"], &wt);
    append(wt.join("app.js"), "// keep unstaged work\n");
    let index_before = fs::read(Path::new(
        h.sh("git", &["rev-parse", "--git-path", "index"], &wt)
            .trim(),
    ))
    .unwrap();
    state
        .execute("UPDATE tasks SET stall_nudges = 2 WHERE id = 3", [])
        .unwrap();
    h.tmux(&["send-keys", "-t", &worker_pane, "C-d"]);
    wait_for(
        || h.agent("codex-1", "status").as_deref() == Some("stopped"),
        "Codex exits but its shell pane stays",
    )
    .await;
    out = call!(lead, "wait_for_tasks", {"timeout_sec": 5});
    has!(out, "codex-1 stopped while task #3");
    has!(out, "restart_worker to relaunch it on the same task");
    lacks!(out, "has not picked up");
    let launched_before = h.agent("codex-1", "launched_at").unwrap();
    out = call!(lead, "restart_worker", {"worker": "codex-1", "codex_args": "-p cx"});
    has!(out, &format!("Restarted codex-1 in pane {worker_pane}"));
    has!(out, "It will pick up task #3");
    assert_eq!(
        h.agent("codex-1", "pane_id").as_deref(),
        Some(worker_pane.as_str())
    );
    assert_eq!(h.agent("codex-1", "status").as_deref(), Some("busy"));
    assert_eq!(h.agent("codex-1", "current_task").as_deref(), Some("3"));
    assert_eq!(h.agent("codex-1", "worktree").as_deref(), wt.to_str());
    assert_eq!(
        h.agent("codex-1", "branch").as_deref(),
        Some("agent/codex-1")
    );
    assert_ne!(h.agent("codex-1", "launched_at").unwrap(), launched_before);
    assert_eq!(h.task_status(3), "assigned");
    let nudges: i64 = state
        .query_row("SELECT stall_nudges FROM tasks WHERE id = 3", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(nudges, 0);
    assert_eq!(read(wt.join("restart-kept.txt")), "keep staged work\n");
    has!(read(wt.join("app.js")), "// keep unstaged work");
    assert_eq!(
        fs::read(Path::new(
            h.sh("git", &["rev-parse", "--git-path", "index"], &wt)
                .trim()
        ))
        .unwrap(),
        index_before
    );
    let saved_args: String = state
        .query_row("SELECT value FROM meta WHERE key = 'codex_args'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(saved_args, "-p cx");
    has!(read(h.repo.join(".agent-bus/run/codex-1.sh")), "-p cx");
    h.pane_has(
        &worker_pane,
        "CODEX started",
        "Codex restarts in the existing pane",
    )
    .await;
    has!(read(wt.join(".fake-codex-args")), "-p\ncx");
    out = call!(lead, "wait_for_tasks", {"timeout_sec": 5});
    lacks!(out, "has not picked up");
    state
        .execute(
            "UPDATE meta SET value = '1' WHERE key = 'startup_stall_sec'",
            [],
        )
        .unwrap();
    out = call!(lead, "wait_for_tasks", {"timeout_sec": 5});
    has!(out, "codex-1 has not picked up task #3");
    let warnings: i64 = state
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE kind = 'worker_not_started' AND task_id = 3",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(warnings, 2, "a restart permits another startup warning");
    state
        .execute(
            "UPDATE meta SET value = '90' WHERE key = 'startup_stall_sec'",
            [],
        )
        .unwrap();
    out = call!(worker, "get_task");
    has!(out, "Add div");
    assert_eq!(h.task_status(3), "in_progress");
    out = call!(lead, "restart_worker", {"worker": "codex-1", "codex_args": ""});
    has!(out, &format!("Restarted codex-1 in pane {worker_pane}"));
    out = call!(worker, "get_task");
    has!(out, "Add div");
    assert_eq!(h.task_status(3), "in_progress");
    h.pane_has(&worker_pane, "CODEX started", "second restart starts")
        .await;
    report_state
        .execute("UPDATE meta SET value = '' WHERE key = 'check_cmd'", [])
        .unwrap();
    let unchecked_worker = h.client("codex-1").await;
    out = call!(unchecked_worker, "report_done", {"task_id": 3, "summary": "Preserved the existing staged and unstaged changes.", "verification": "test ! -e CHECK_FAIL\nexit 0 (no output)"});
    has!(out, "The lead has been told");
    lacks!(out, "Bus check");
    let summary: String = h
        .db()
        .query_row("SELECT summary FROM tasks WHERE id = 3", [], |r| r.get(0))
        .unwrap();
    has!(
        summary,
        "## Verification\ntest ! -e CHECK_FAIL\nexit 0 (no output)"
    );
    lacks!(summary, "Bus check");
    unchecked_worker.cancel().await.unwrap();
    report_state
        .execute(
            "UPDATE meta SET value = ?1 WHERE key = 'check_cmd'",
            [CHECK],
        )
        .unwrap();
    out = call!(lead, "request_changes", {"task_id": 3, "feedback": "Please preserve the existing staged changes."});
    has!(out, "Sent round 1 feedback to codex-1");
    out = call!(lead, "restart_worker", {"worker": "codex-1"});
    has!(out, "It will pick up task #3");
    assert_eq!(h.task_status(3), "changes_requested");
    out = call!(worker, "get_task");
    has!(out, "Please preserve the existing staged changes.");
    assert_eq!(h.task_status(3), "in_progress");

    step("A second exit on the same task reports again; a missing pane is replaced");
    h.tmux(&["kill-pane", "-t", &worker_pane]);
    assert_eq!(
        h.tmux(&["list-windows", "-t", SESSION, "-F", "#{window_name}"])
            .trim(),
        "lead"
    );
    has!(
        stdout(&h.cli(&["status", "--line"])),
        "codex-1 ✕ stopped #3"
    );
    out = call!(lead, "wait_for_tasks", {"timeout_sec": 5});
    has!(out, "codex-1 stopped while task #3");
    let stopped: i64 = state
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE kind = 'worker_stopped' AND task_id = 3",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stopped, 2);
    let t0 = Instant::now();
    out = call!(lead, "wait_for_tasks", {"timeout_sec": 5});
    lacks!(out, "stopped while");
    assert!(
        t0.elapsed() < Duration::from_secs(4),
        "a dead worker's task is not waited on"
    );
    out = call!(lead, "restart_worker", {"worker": "codex-1"});
    has!(out, "It will pick up task #3");
    let replacement = h.agent("codex-1", "pane_id").unwrap();
    assert_ne!(replacement, worker_pane);
    assert_eq!(
        h.tmux(&[
            "display-message",
            "-p",
            "-t",
            &replacement,
            "#{window_name}"
        ])
        .trim(),
        "workers"
    );
    h.pane_has(&replacement, "CODEX started", "missing pane replaced")
        .await;

    step("Restart leaves a pane with a different owner untouched");
    h.tmux(&["send-keys", "-t", &replacement, "C-d"]);
    wait_for(
        || h.agent("codex-1", "status").as_deref() == Some("stopped"),
        "replacement Codex exits",
    )
    .await;
    h.tmux(&["set-option", "-p", "-t", &replacement, "@agent", "other"]);
    let original_process = h.tmux(&[
        "display-message",
        "-p",
        "-t",
        &replacement,
        "#{pane_id} #{pane_pid} #{@agent} #{pane_dead}",
    ]);
    out = call!(lead, "restart_worker", {"worker": "codex-1"});
    has!(out, "It will pick up task #3");
    let owned_pane = h.agent("codex-1", "pane_id").unwrap();
    assert_ne!(owned_pane, replacement);
    assert_eq!(
        h.tmux(&[
            "display-message",
            "-p",
            "-t",
            &replacement,
            "#{pane_id} #{pane_pid} #{@agent} #{pane_dead}",
        ]),
        original_process
    );
    assert!(h.capture(&replacement).is_some());
    h.pane_has(&owned_pane, "CODEX started", "worker gets a new owned pane")
        .await;
    fs::remove_file(wt.join(".fake-codex-args")).unwrap();
    out = call!(lead, "cancel_task", {"task_id": 3});
    has!(out, "Task #3 cancelled");
    out = call!(lead, "stop_worker", {"worker": "codex-1"});
    has!(out, "Stopped codex-1");

    step("Delegation revives a stopped clean merged worker instead of creating another");
    out = call!(lead, "delegate_task", {"title": "Reuse stopped", "brief": "Verify that this task uses the stopped worker and its existing worktree."});
    has!(out, "Task #4 assigned to codex-1 (restarted worker)");
    assert_eq!(h.agent("codex-2", "pane_id"), None);
    assert_eq!(h.agent("codex-1", "worktree").as_deref(), wt.to_str());
    let revived = h.agent("codex-1", "pane_id").unwrap();
    h.pane_has(&revived, "CODEX started", "stopped worker revived")
        .await;
    fs::remove_file(wt.join(".fake-codex-args")).unwrap();
    // A stopped worker with an open task is not a revival candidate.
    assert!(h.cli(&["mark-stopped", "codex-1"]).status.success());
    out = call!(lead, "delegate_task", {"title": "Avoid open task", "brief": "Use a different worker because the stopped worker still holds an open task."});
    has!(out, "Task #5 assigned to codex-2 (new worker)");
    let second = h.agent("codex-2", "pane_id").unwrap();
    assert_eq!(
        h.tmux(&["display-message", "-p", "-t", &second, "#{window_name}"])
            .trim(),
        "workers"
    );
    assert_eq!(
        h.tmux(&["list-panes", "-t", "=abtest:=lead", "-F", "#{pane_id}"])
            .lines()
            .count(),
        1
    );
    assert_eq!(
        h.tmux(&["display-message", "-p", "-t", "=abtest:", "#{window_name}"])
            .trim(),
        "lead"
    );
    out = call!(lead, "stop_worker", {"worker": "codex-2", "remove_worktree": true});
    has!(out, "Stopped codex-2");
    out = call!(lead, "cancel_task", {"task_id": 4});
    has!(out, "Task #4 cancelled");
    fs::write(wt.join("dirty.txt"), "do not discard\n").unwrap();
    out = call!(lead, "delegate_task", {"title": "Avoid dirty worker", "brief": "Use a different worker because the stopped worktree has uncommitted changes."});
    has!(out, "Task #6 assigned to codex-2 (restarted worker)");
    assert_eq!(read(wt.join("dirty.txt")), "do not discard\n");
    out = call!(lead, "stop_worker", {"worker": "codex-2", "remove_worktree": true});
    has!(out, "Stopped codex-2");
    out = call_err!(lead, "restart_worker", {"worker": "codex-2"});
    has!(out, "worktree is missing");
    fs::remove_file(wt.join("dirty.txt")).unwrap();
    h.sh(
        "git",
        &["commit", "--allow-empty", "-qm", "unmerged worker commit"],
        &wt,
    );
    out = call!(lead, "delegate_task", {"title": "Avoid unmerged worker", "brief": "Use a different worker because the stopped worker has an unmerged commit."});
    has!(out, "Task #7 assigned to codex-2 (restarted worker)");
    out = call_err!(lead, "restart_worker", {"worker": "lead"});
    has!(out, "No worker named 'lead'");
    out = call_err!(lead, "restart_worker", {"worker": "missing"});
    has!(out, "No worker named 'missing'");

    step("approve_task merges work that the worker committed itself");
    let committed_wt = PathBuf::from(h.agent("codex-2", "worktree").unwrap());
    let mut committer = h.client("codex-2").await;
    call!(committer, "get_task");
    fs::write(
        committed_wt.join("committed.js"),
        "export const committed = true;\n",
    )
    .unwrap();
    h.sh("git", &["add", "-A"], &committed_wt);
    h.sh(
        "git",
        &["commit", "-qm", "worker committed its own work"],
        &committed_wt,
    );
    call!(committer, "report_done", {"task_id": 7, "summary": "Added committed.js and committed it.", "verification": "git status --porcelain\n(no output)"});
    state
        .execute(
            "UPDATE meta SET value = 'true' WHERE key = 'keep_worktrees'",
            [],
        )
        .unwrap();
    out = call!(lead, "approve_task", {"task_id": 7});
    assert!(
        committed_wt.exists(),
        "keep_worktrees preserves merged workers"
    );
    lacks!(out, "Removed worker");
    println!("  {out}");
    has!(out, "Nothing to commit.");
    has!(out, "Merged into main.");
    assert_eq!(h.task_status(7), "merged");
    assert!(
        h.repo.join("committed.js").exists(),
        "the worker's own commit reached main"
    );
    assert_eq!(
        h.git(&["rev-list", "--count", "main..agent/codex-2"])
            .trim(),
        "0"
    );

    step("A busy worker whose pane stops changing is reported and gets its waiting notice");
    let silent_pane = h.agent("codex-2", "pane_id").unwrap();
    let merged_only = json!([
        "Must not remove left.txt",
        {"text": "left.txt and right.txt never exist together", "cmd": "! { test -e left.txt && test -e right.txt; }"}
    ]);
    out = call!(lead, "delegate_task", {"title": "Add right", "brief": "Add right.txt beside the other files.", "worker": "codex-2", "acceptance": merged_only});
    has!(out, "Task #8 assigned to codex-2");
    // codex-2 never ended its last turn, so the bus still sees it as busy and holds the notice.
    assert_eq!(h.agent("codex-2", "status").as_deref(), Some("busy"));
    assert!(!h.capture(&silent_pane).unwrap().contains("new task #8"));
    state
        .execute(
            "INSERT INTO meta(key, value) VALUES('worker_silent_sec', '1') \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [],
        )
        .unwrap();
    for _ in 0..4 {
        out = call!(lead, "wait_for_tasks", {"timeout_sec": 5, "task_ids": [8]});
        if out.contains("without any change in its pane") {
            break;
        }
    }
    has!(out, "codex-2 has been busy on task #8");
    has!(out, "without any change in its pane");
    has!(out, "CODEX");
    h.pane_has(&silent_pane, "new task #8", "silent worker gets its notice")
        .await;
    state
        .execute(
            "UPDATE meta SET value = '600' WHERE key = 'worker_silent_sec'",
            [],
        )
        .unwrap();
    assert_eq!(
        h.db()
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE kind = 'worker_silent' AND task_id = 8",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
    println!("  silent busy worker reported once; its held notice was typed ✓");

    step("approve_task checks the merged result when main moved");
    call!(committer, "get_task");
    fs::write(committed_wt.join("right.txt"), "right\n").unwrap();
    call!(committer, "report_done", {"task_id": 8, "summary": "Added right.txt.", "verification": "test -e right.txt\nexit 0 (no output)"});
    fs::write(h.repo.join("left.txt"), "left\n").unwrap();
    h.git(&["add", "left.txt"]);
    h.git(&["commit", "-qm", "user adds left"]);
    let moved_main = h.git(&["rev-parse", "main"]).trim().to_owned();
    out = call_err!(lead, "approve_task", {"task_id": 8});
    println!("  {}", out.lines().next().unwrap_or_default());
    has!(out, "criterion #2");
    has!(out, "Nothing was committed");
    has!(
        out,
        &format!(
            "The changes were moved onto main {} before the checks",
            &moved_main[..10]
        )
    );
    assert_eq!(h.task_status(8), "done");
    assert!(!h.repo.join("right.txt").exists(), "main must stay green");
    assert!(committed_wt.join("left.txt").exists());
    assert!(committed_wt.join("right.txt").exists());
    assert_eq!(
        h.db()
            .query_row("SELECT base_commit FROM tasks WHERE id = 8", [], |r| r
                .get::<_, String>(
                0
            ))
            .unwrap(),
        moved_main
    );
    out = call!(lead, "get_task_diff", {"task_id": 8});
    has!(out, "Merge check: main has not moved");
    has!(out, "Comparing: task base");
    state
        .execute(
            "UPDATE meta SET value = 'false' WHERE key = 'keep_worktrees'",
            [],
        )
        .unwrap();
    out = call!(lead, "approve_task", {"task_id": 8, "skip_check": true});
    has!(out, "Merged into main.");
    assert!(h.repo.join("right.txt").exists());
    println!("  check ran on main + the change; a red combination was not merged ✓");
    committer.close().await.unwrap();
    drop(state);

    step("agent-bus down --remove-worktrees");
    lead.close().await.unwrap();
    worker.close().await.unwrap();
    let safe_down = h.cli(&["down"]);
    assert!(safe_down.status.success(), "{}", stderr(&safe_down));
    has!(
        stdout(&safe_down),
        "Kept worker codex-1's worktree: its branch has unmerged commits."
    );
    assert!(wt.exists(), "default down preserves unmerged work");
    let down = h.cli(&["down", "--remove-worktrees"]);
    println!("{} {}", stdout(&down).trim(), stderr(&down).trim());
    assert!(!h
        .command("tmux", &h.repo)
        .args(["has-session", "-t", &format!("={SESSION}")])
        .output()
        .unwrap()
        .status
        .success());
    step("Split layout preserves pane replacement, old metadata and the user's F2 binding");
    h.tmux(&["-f", "/dev/null", "new-session", "-d", "-s", "bootstrap"]);
    h.tmux(&["bind-key", "-n", "F2", "display-message", "my F2"]);
    let up = h.cli(&[
        "up",
        "--no-attach",
        "--session",
        SESSION,
        "--layout",
        "split",
    ]);
    assert!(up.status.success(), "{}", stderr(&up));
    has!(stdout(&up), "F2 was left alone");
    lacks!(stdout(&up), "Use F2");
    lacks!(stdout(&up), "agent-bus view [lead|workers]");
    has!(h.tmux(&["list-keys", "-T", "root", "F2"]), "my F2");
    h.tmux(&["kill-session", "-t", "=bootstrap"]);
    wait_for(
        || h.agent("lead", "status").as_deref() == Some("idle"),
        "split lead registers",
    )
    .await;
    let mut lead = h.client("lead").await;
    let out = call!(lead, "delegate_task", {"title": "Split compatibility", "brief": "Check worker layout."});
    has!(out, "assigned to codex-2");
    let split_pane = h.agent("codex-2", "pane_id").unwrap();
    assert_eq!(
        h.tmux(&["list-windows", "-t", SESSION, "-F", "#{window_name}"])
            .trim(),
        "lead"
    );
    assert_eq!(
        h.tmux(&["list-panes", "-t", "=abtest:=lead", "-F", "#{pane_id}"])
            .lines()
            .count(),
        2
    );
    h.tmux(&["kill-pane", "-t", &split_pane]);
    let db = Connection::open(h.repo.join(".agent-bus/bus.db")).unwrap();
    db.execute("DELETE FROM meta WHERE key = 'layout'", [])
        .unwrap();
    call!(lead, "restart_worker", {"worker": "codex-2"});
    assert_ne!(h.agent("codex-2", "pane_id").unwrap(), split_pane);
    assert_eq!(
        h.tmux(&["list-panes", "-t", "=abtest:=lead", "-F", "#{pane_id}"])
            .lines()
            .count(),
        2
    );
    let missing = h.cli(&["view", "workers"]);
    assert!(!missing.status.success());
    has!(stderr(&missing), "Window 'workers' does not exist");
    lead.close().await.unwrap();
    let kept = h.cli(&["down", "--keep-worktrees"]);
    assert!(kept.status.success());
    has!(stdout(&kept), "Worktrees are kept in .agent-bus/worktrees.");
    let split_dir = PathBuf::from(h.agent("codex-2", "worktree").unwrap());
    assert!(split_dir.exists());
    let kept = h.cli(&["down"]);
    assert!(kept.status.success());
    has!(
        stdout(&kept),
        "Kept worker codex-2's worktree: it holds an open task."
    );
    assert!(split_dir.exists());
    // A failed worker cleanup must not skip later workers or leave the session running.
    h.tmux(&["new-session", "-d", "-s", SESSION]);
    db.execute(
        "UPDATE agents SET worktree = ? WHERE name = 'codex-1'",
        [h.repo.to_str().unwrap()],
    )
    .unwrap();
    let down = h.cli(&["down", "--remove-worktrees"]);
    assert!(down.status.success(), "{}", stderr(&down));
    has!(stdout(&down), "Could not remove worker codex-1's worktree:");
    has!(stdout(&down), "Stopped codex-2.");
    assert!(!split_dir.exists(), "later workers are still removed");
    assert!(
        h.repo.join(".git").is_dir(),
        "the main worktree is preserved"
    );
    assert!(!h
        .command("tmux", &h.repo)
        .args(["has-session", "-t", &format!("={SESSION}")])
        .output()
        .unwrap()
        .status
        .success());
    db.execute(
        "UPDATE agents SET worktree = ? WHERE name = 'codex-1'",
        [wt.to_str().unwrap()],
    )
    .unwrap();
    let missing = h.cli(&["view", "lead"]);
    assert!(!missing.status.success());
    has!(stderr(&missing), "is not running");

    step("Optional tmux UI failures still reach attach and do not advertise F2");
    let shim_dir = h.tmp.path().join("tmux-shim");
    fs::create_dir(&shim_dir).unwrap();
    let shim = shim_dir.join("tmux");
    let real_tmux = h.sh("bash", &["-c", "command -v tmux"], &h.repo);
    fs::write(&shim, format!(r#"#!/bin/sh
case "$*" in
  *bind-key*) touch "$0.bind-called"; echo 'unsupported command block' >&2; exit 1 ;;
  *'@agent_bus'*)
    if [ "$AGENT_BUS_TEST_MARKER_FAIL" = 1 ]; then echo 'unsupported session marker' >&2; exit 1; fi ;;
  *status-right*|*status-interval*) echo 'unsupported status option' >&2; exit 1 ;;
  *attach-session*) touch "$0.attached"; exit 0 ;;
esac
exec '{}' "$@"
"#, real_tmux.trim().replace('\'', "'\"'\"'"))).unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
    for marker_fails in [false, true] {
        h.tmux(&["-f", "/dev/null", "new-session", "-d", "-s", "bootstrap"]);
        let up = h
            .command(&h.binary, &h.repo)
            .args(["up", "--session", SESSION])
            .env(
                "PATH",
                format!("{}:{}", shim_dir.display(), std::env::var("PATH").unwrap()),
            )
            .env(
                "AGENT_BUS_TEST_MARKER_FAIL",
                if marker_fails { "1" } else { "0" },
            )
            .output()
            .unwrap();
        assert!(up.status.success(), "{}", stderr(&up));
        has!(stderr(&up), "Could not set up the tmux status line");
        has!(stderr(&up), "Could not set up the tmux F2 toggle");
        lacks!(stdout(&up), "Use F2");
        has!(stdout(&up), "Use `agent-bus view [lead|workers]`");
        assert!(
            shim.with_extension("attached").exists(),
            "up must continue to attach"
        );
        assert_eq!(
            shim.with_extension("bind-called").exists(),
            !marker_fails,
            "skip F2 binding if the session marker fails"
        );
        h.tmux(&["kill-session", "-t", "=bootstrap"]);
        assert!(h.cli(&["down"]).status.success());
        fs::remove_file(shim.with_extension("attached")).unwrap();
        if !marker_fails {
            fs::remove_file(shim.with_extension("bind-called")).unwrap();
        }
    }
    println!("\n✅ E2E PASSED");
}

async fn review_scenario(h: &Harness) {
    step("Independent read-only reviewer: exact snapshot, report, reuse and cancellation");
    h.git(&["init", "-q", "-b", "main"]);
    h.git(&["config", "user.email", "t@t"]);
    h.git(&["config", "user.name", "tester"]);
    fs::write(h.repo.join(".gitignore"), ".fake-*-args\ntarget/\n").unwrap();
    fs::write(
        h.repo.join("app.js"),
        "export const sub = (a, b) => a - b;\n",
    )
    .unwrap();
    h.git(&["add", "."]);
    h.git(&["commit", "-qm", "init"]);
    let up = h.cli(&[
        "up",
        "--no-attach",
        "--session",
        SESSION,
        "--max-workers",
        "2",
        "--check",
        CHECK,
    ]);
    assert!(up.status.success(), "{}", stderr(&up));
    wait_for(
        || h.agent("lead", "pane_id").is_some(),
        "review lead registers",
    )
    .await;
    let mut lead = h.client("lead").await;
    let mut out = call!(lead, "delegate_task", {
        "title": "Change subtraction", "brief": "Change the subtraction function and verify its behavior.",
        "acceptance": ["Must keep unrelated files"]
    });
    has!(out, "Task #1 assigned to codex-1");
    let implementation = PathBuf::from(h.agent("codex-1", "worktree").unwrap());
    wait_for(
        || implementation.join(".fake-codex-args").exists(),
        "implementer starts",
    )
    .await;
    let mut worker = h.client("codex-1").await;
    call!(worker, "get_task");
    out = call_err!(lead, "request_review", {"task_id": 1});
    has!(out, "only a done implementation task");
    out = call_err!(worker, "report_review", {"verdict":"approve","summary":"No issues","findings":[],"verification":"check passed"});
    has!(out, "implementation task; use report_done");
    call!(lead, "amend_task", {"task_id":1,"note":"Preserve the existing exported name while changing the implementation."});
    call!(worker, "get_task");
    fs::write(
        implementation.join("app.js"),
        "export const sub = (a, b) => a + b;\n",
    )
    .unwrap();
    h.sh("git", &["add", "app.js"], &implementation);
    fs::write(
        implementation.join("app.js"),
        "export const sub = (a, b) => a + b + 0;\n",
    )
    .unwrap();
    fs::write(
        implementation.join("new.txt"),
        "snapshot includes untracked files\n",
    )
    .unwrap();
    let index_path = implementation.join(
        h.sh(
            "git",
            &["rev-parse", "--git-path", "index"],
            &implementation,
        )
        .trim(),
    );
    let index = fs::read(&index_path).unwrap();
    let implementation_head = h.sh("git", &["rev-parse", "HEAD"], &implementation);
    call!(worker, "report_done", {"task_id":1,"summary":"Changed sub and added new.txt","verification":"project check passed"});
    call!(lead, "wait_for_tasks", {"timeout_sec":5});
    out = call_err!(lead, "request_review", {"task_id":1,"worker":"codex-1"});
    has!(out, "cannot review its own task");
    out = call!(lead, "request_review", {"task_id":1,"focus":"Check subtraction with positive inputs."});
    has!(out, "Review task #2 of task #1 assigned to claude-1");
    let reviewer_dir = PathBuf::from(h.agent("claude-1", "worktree").unwrap());
    wait_for(
        || reviewer_dir.join(".fake-claude-args").exists(),
        "reviewer starts",
    )
    .await;
    assert!(!h
        .command("git", &reviewer_dir)
        .args(["symbolic-ref", "-q", "HEAD"])
        .output()
        .unwrap()
        .status
        .success());
    assert_eq!(
        h.sh("git", &["rev-parse", "HEAD^"], &reviewer_dir),
        implementation_head
    );
    assert_eq!(h.git(&["rev-parse", "agent/claude-1"]), implementation_head);
    assert_eq!(
        read(reviewer_dir.join("app.js")),
        read(implementation.join("app.js"))
    );
    assert_eq!(
        read(reviewer_dir.join("new.txt")),
        read(implementation.join("new.txt"))
    );
    assert_eq!(fs::read(&index_path).unwrap(), index);
    out = call_err!(lead, "request_review", {"task_id":1});
    has!(out, "Review task #2 of task #1 is already open");
    out = call_err!(lead, "request_review", {"task_id":2});
    has!(out, "requires an implementation task");
    out = call!(lead, "get_task_diff", {"task_id":1});
    has!(out, "Independent review");
    has!(out, "(review #2 in progress by claude-1)");
    let mut reviewer = h.client("claude-1").await;
    out = call!(reviewer, "get_task");
    for needle in [
        "Check subtraction with positive inputs.",
        "detached at review snapshot",
        "Preserve the existing exported name",
        "Must keep unrelated files",
        "Changed sub and added new.txt",
        "git diff HEAD^",
        "Do NOT modify",
        "report_review",
    ] {
        has!(out, needle);
    }
    lacks!(out, "(branch agent/claude-1)");
    out = call_err!(reviewer, "report_done", {"task_id":2,"summary":"Reviewed the change","verification":"check passed"});
    has!(out, "review task; use report_review");
    let report = json!({
        "verdict":"request_changes", "summary":"Subtraction adds positive inputs.",
        "findings":[{"severity":"blocking","file":"app.js","line":1,"issue":"Uses addition instead of subtraction","scenario":"sub(3, 1) returns 4 instead of 2"}],
        "verification":"test ! -e CHECK_FAIL: exit 0"
    });
    let mut invalid_report = report.clone();
    invalid_report["findings"][0]["line"] = json!(0);
    let result = reviewer
        .call_tool(params("report_review", invalid_report))
        .await
        .unwrap();
    assert_eq!(result.is_error, Some(true));
    fs::write(reviewer_dir.join("app.js"), "reviewer edited this\n").unwrap();
    fs::write(reviewer_dir.join("stray.txt"), "untracked reviewer edit").unwrap();
    out = tool(&reviewer, "report_review", report.clone(), true).await;
    has!(out, "Your changes were discarded");
    assert!(!reviewer_dir.join("stray.txt").exists());
    assert_eq!(
        read(reviewer_dir.join("app.js")),
        read(implementation.join("app.js"))
    );
    assert_eq!(h.task_status(2), "in_progress");
    assert!(h
        .db()
        .query_row(
            "SELECT review_result IS NULL FROM tasks WHERE id = 2",
            [],
            |r| r.get::<_, bool>(0)
        )
        .unwrap());
    assert!(!h.repo.join(".agent-bus/logs/reviews.jsonl").exists());
    fs::create_dir(reviewer_dir.join("target")).unwrap();
    fs::write(
        reviewer_dir.join("target/build"),
        "ignored build output is allowed",
    )
    .unwrap();
    out = call!(reviewer, "report_review", report);
    has!(out, "Your review is saved");
    assert_eq!(h.task_status(2), "reviewed");
    assert_eq!(h.agent("claude-1", "current_task"), None);
    assert_eq!(h.agent("claude-1", "status").as_deref(), Some("idle"));
    assert_eq!(
        h.sh("git", &["branch", "--show-current"], &reviewer_dir)
            .trim(),
        "agent/claude-1"
    );
    assert_eq!(
        h.sh("git", &["status", "--porcelain"], &reviewer_dir)
            .trim(),
        ""
    );
    assert_eq!(
        h.sh("git", &["rev-parse", "HEAD"], &reviewer_dir),
        h.git(&["rev-parse", "HEAD"])
    );
    let entry: Value =
        serde_json::from_str(read(h.repo.join(".agent-bus/logs/reviews.jsonl")).trim()).unwrap();
    assert_eq!(entry["decision"], "independent_review");
    assert_eq!(entry["blocking"], 1);
    out = call!(lead, "wait_for_tasks", {"timeout_sec":5});
    has!(out, "[agent-bus] claude-1 finished review #2 of task #1: request_changes (1 blocking, 0 should_fix, 0 nit)");
    out = call!(lead, "get_task_diff", {"task_id":1});
    for needle in [
        "Independent review",
        "claude-1: request_changes",
        "[blocking] app.js:1",
        "sub(3, 1) returns 4 instead of 2",
    ] {
        has!(out, needle);
    }
    lacks!(out, "reviewed an older snapshot");
    fs::write(
        implementation.join("newer.txt"),
        "new change after review\n",
    )
    .unwrap();
    out = call!(lead, "get_task_diff", {"task_id":1});
    has!(out, "(reviewed an older snapshot)");
    assert_eq!(fs::read(&index_path).unwrap(), index);
    out = call!(lead, "request_review", {"task_id":1,"worker":"claude-1"});
    has!(out, "Review task #3 of task #1 assigned to claude-1");
    lacks!(out, "(new worker)");
    out = call!(lead, "get_task_diff", {"task_id":1});
    has!(out, "(review #3 in progress by claude-1)");
    has!(out, "Uses addition instead of subtraction");
    // Cancellation and restart must preserve detachment until the review ends.
    call!(lead, "restart_worker", {"worker":"claude-1"});
    assert!(!h
        .command("git", &reviewer_dir)
        .args(["symbolic-ref", "-q", "HEAD"])
        .output()
        .unwrap()
        .status
        .success());
    let review_lock = reviewer_dir.join(
        h.sh(
            "git",
            &["rev-parse", "--git-path", "index.lock"],
            &reviewer_dir,
        )
        .trim(),
    );
    fs::write(&review_lock, "simulate another git process").unwrap();
    out = call_err!(lead, "cancel_task", {"task_id":3,"reason":"Review no longer needed"});
    has!(out, "index.lock");
    assert_eq!(h.task_status(3), "assigned");
    assert_eq!(h.agent("claude-1", "current_task").as_deref(), Some("3"));
    fs::remove_file(&review_lock).unwrap();
    call!(lead, "cancel_task", {"task_id":3,"reason":"Review no longer needed"});
    assert_eq!(h.task_status(3), "cancelled");
    out = call!(lead, "get_task_diff", {"task_id":1});
    has!(out, "Uses addition instead of subtraction");
    lacks!(out, "in progress by");
    assert_eq!(h.agent("claude-1", "current_task"), None);
    assert_eq!(
        h.sh("git", &["branch", "--show-current"], &reviewer_dir)
            .trim(),
        "agent/claude-1"
    );
    assert_eq!(
        h.sh("git", &["status", "--porcelain"], &reviewer_dir)
            .trim(),
        ""
    );
    out = call!(lead, "delegate_task", {"agent":"claude","worker":"claude-1","title":"Reuse reviewer","brief":"Verify the reviewer is reusable after review cancellation."});
    has!(out, "Task #4 assigned to claude-1");
    call!(lead, "cancel_task", {"task_id":4});
    out = call!(lead, "request_review", {"task_id":1,"agent":"claude"});
    has!(out, "Review task #5 of task #1 assigned to claude-1");
    fs::write(&review_lock, "simulate another git process").unwrap();
    out = call_err!(lead, "stop_worker", {"worker":"claude-1"});
    has!(out, "index.lock");
    assert_eq!(h.task_status(5), "assigned");
    assert_eq!(h.agent("claude-1", "current_task").as_deref(), Some("5"));
    fs::remove_file(&review_lock).unwrap();
    call!(lead, "stop_worker", {"worker":"claude-1"});
    assert_eq!(h.task_status(5), "cancelled");
    out = call!(lead, "get_task_diff", {"task_id":1});
    has!(out, "Uses addition instead of subtraction");
    lacks!(out, "in progress by");
    assert_eq!(
        h.sh("git", &["branch", "--show-current"], &reviewer_dir)
            .trim(),
        "agent/claude-1"
    );
    assert_eq!(fs::read(&index_path).unwrap(), index);
    // An explicit worker overrides both role_reviewer and the opposite-kind default.
    out = call!(lead, "delegate_task", {"agent":"codex","title":"Ready second Codex","brief":"Prepare a second Codex worker for an explicit review assignment."});
    has!(out, "Task #6 assigned to codex-2");
    let codex_dir = PathBuf::from(h.agent("codex-2", "worktree").unwrap());
    wait_for(
        || codex_dir.join(".fake-codex-args").exists(),
        "second Codex starts",
    )
    .await;
    call!(lead, "cancel_task", {"task_id":6});
    let write_db = Connection::open(h.repo.join(".agent-bus/bus.db")).unwrap();
    write_db.execute("INSERT INTO meta(key,value) VALUES ('role_reviewer','claude') ON CONFLICT(key) DO UPDATE SET value='claude'", []).unwrap();
    out = call!(lead, "request_review", {"task_id":1,"worker":"codex-2"});
    has!(out, "Review task #7 of task #1 assigned to codex-2");
    let mut same_kind = h.client("codex-2").await;
    call!(same_kind, "get_task");
    let review_head = h.sh("git", &["rev-parse", "HEAD"], &codex_dir);
    call!(same_kind, "report_blocked", {"task_id":7,"question":"Should this include positive-input subtraction?"});
    out = call_err!(lead, "request_changes", {"task_id":7,"feedback":"Only inspect the existing code."});
    has!(
        out,
        "review task; answer a blocked reviewer with send_message"
    );
    out = call_err!(lead, "request_changes", {"task_id":7,"feedback":"Only inspect the existing code.","update_base":true});
    has!(
        out,
        "review task; answer a blocked reviewer with send_message"
    );
    out = call_err!(lead, "approve_task", {"task_id":7});
    has!(
        out,
        "review task; answer a blocked reviewer with send_message"
    );
    out = call_err!(lead, "amend_task", {"task_id":7,"note":"Inspect only existing code."});
    has!(
        out,
        "review task; answer a blocked reviewer with send_message"
    );
    assert_eq!(h.task_status(7), "blocked");
    assert_eq!(h.sh("git", &["rev-parse", "HEAD"], &codex_dir), review_head);
    call!(lead, "send_message", {"to":"codex-2","task_id":7,"text":"Yes, review positive-input subtraction."});
    assert_eq!(h.task_status(7), "in_progress");
    call!(same_kind, "read_inbox");

    let report = json!({"verdict":"approve","summary":"Review verified against the snapshot.","findings":[],"verification":"project check: exit 0"});
    write_db.execute_batch("CREATE TRIGGER reject_review BEFORE UPDATE ON tasks WHEN NEW.id=7 AND NEW.status='reviewed' BEGIN SELECT RAISE(ABORT, 'simulated report write failure'); END;").unwrap();
    out = tool(&same_kind, "report_review", report.clone(), true).await;
    has!(out, "simulated report write failure");
    assert_eq!(h.task_status(7), "in_progress");
    assert_eq!(h.agent("codex-2", "current_task").as_deref(), Some("7"));
    assert!(!h
        .command("git", &codex_dir)
        .args(["symbolic-ref", "-q", "HEAD"])
        .output()
        .unwrap()
        .status
        .success());
    assert_eq!(h.git(&["rev-parse", "agent/codex-2"]), implementation_head);
    write_db
        .execute_batch("DROP TRIGGER reject_review;")
        .unwrap();

    // A stored review survives a subsequent restore failure, and the lead sees the failure.
    let codex_lock = codex_dir.join(
        h.sh(
            "git",
            &["rev-parse", "--git-path", "index.lock"],
            &codex_dir,
        )
        .trim(),
    );
    fs::write(&codex_lock, "simulate another git process").unwrap();
    out = tool(&same_kind, "report_review", report, false).await;
    has!(out, "Your review is saved");
    has!(out, "worktree failed");
    assert_eq!(h.task_status(7), "reviewed");
    assert_eq!(h.agent("codex-2", "current_task"), None);
    out = call!(lead, "wait_for_tasks", {"timeout_sec":5});
    has!(out, "restoring codex-2's worktree failed");
    out = call_err!(lead, "delegate_task", {"worker":"codex-2","title":"Avoid detached worker","brief":"A detached reviewer must not receive implementation work."});
    has!(out, "its worktree is not on branch agent/codex-2");
    fs::remove_file(&codex_lock).unwrap();
    h.sh("git", &["checkout", "agent/codex-2"], &codex_dir);
    assert_eq!(
        h.sh("git", &["status", "--porcelain"], &codex_dir).trim(),
        ""
    );
    out = call_err!(same_kind, "report_review", {"verdict":"approve","summary":"A retry must not reset a branch.","findings":[],"verification":"already reported"});
    has!(out, "no current review task");
    assert_eq!(h.git(&["rev-parse", "agent/codex-2"]), implementation_head);
    step("Planner snapshots and approval without merging; tester normal check and merge");
    out = call_err!(lead, "delegate_task", {"role":"invalid","title":"Invalid role","brief":"Refuse an unknown worker role before assigning any task."});
    has!(out, "expected implementer, planner or tester");
    out = call_err!(lead, "delegate_task", {"role":"planner","title":"No commands","brief":"A read-only planner must not get executable acceptance commands.","acceptance":[{"text":"No writes","cmd":"touch forbidden"}]});
    has!(out, "text criteria only");
    let main_before_plan = h.git(&["rev-parse", "HEAD"]);
    call!(lead, "delegate_task", {"role":"planner","worker":"codex-2","title":"Plan subtraction tests","brief":"Investigate subtraction and propose an ordered test and implementation plan.","acceptance":["Must not change files"]});
    let plan_id: i64 = h.agent("codex-2", "current_task").unwrap().parse().unwrap();
    assert_eq!(
        h.db()
            .query_row("SELECT kind FROM tasks WHERE id=?", [plan_id], |r| r
                .get::<_, String>(0))
            .unwrap(),
        "plan"
    );
    out = call!(same_kind, "get_task");
    has!(out, "detached at plan snapshot");
    has!(out, "Planner task: read-only investigation");
    assert_eq!(
        h.sh("git", &["rev-parse", "HEAD"], &codex_dir),
        main_before_plan
    );
    assert!(h
        .sh("git", &["branch", "--show-current"], &codex_dir)
        .trim()
        .is_empty());
    // An ignored marker makes the configured check fail if either planner operation runs it.
    writeln!(
        OpenOptions::new()
            .append(true)
            .open(h.repo.join(".git/info/exclude"))
            .unwrap(),
        "CHECK_FAIL"
    )
    .unwrap();
    fs::write(
        codex_dir.join("CHECK_FAIL"),
        "check must be skipped for plans",
    )
    .unwrap();
    out = call_err!(same_kind, "report_done", {"task_id":plan_id,"summary":"The existing code already satisfies this","verification":"Read app.js","outcome":"no_change"});
    has!(out, "planner tasks always produce a plan");
    assert_eq!(h.task_status(plan_id), "in_progress");
    fs::write(codex_dir.join("planner-stray"), "forbidden edit").unwrap();
    out = call_err!(same_kind, "report_done", {"task_id":plan_id,"summary":"Plan: inspect app.js, then add independent tests.","verification":"Read app.js and reviewed the exports."});
    has!(out, "discarded back to the plan snapshot");
    assert!(!codex_dir.join("planner-stray").exists());
    assert_eq!(h.task_status(plan_id), "in_progress");
    call!(same_kind, "report_done", {"task_id":plan_id,"summary":"Plan: inspect app.js, then add independent tests.","verification":"Read app.js and reviewed the exports."});
    assert_eq!(h.task_status(plan_id), "done");
    out = call!(lead, "get_task_diff", {"task_id":plan_id});
    has!(out, "read-only; no diff or merge check");
    has!(out, "Plan: inspect app.js");
    out = call_err!(lead, "request_review", {"task_id":plan_id});
    has!(out, "planner task");
    out = call_err!(lead, "request_changes", {"task_id":plan_id,"feedback":"Refresh the investigation against the latest base.","update_base":true});
    has!(out, "Planner tasks cannot use update_base");
    call!(lead, "request_changes", {"task_id":plan_id,"feedback":"Include ordered tasks, dependencies and acceptance commands in the plan summary."});
    out = call!(same_kind, "get_task");
    has!(out, "Review feedback (round 1)");
    assert!(h
        .sh("git", &["branch", "--show-current"], &codex_dir)
        .trim()
        .is_empty());
    call!(same_kind, "report_done", {"task_id":plan_id,"summary":"Plan: add independent subtraction tests, then review and merge them. Verify with node role.test.mjs. No production changes.","verification":"Read app.js; confirmed the public sub export."});
    out = call!(lead, "approve_task", {"task_id":plan_id,"rationale":"The read-only plan covers the requested test scope."});
    has!(out, "accepted (approved). Nothing was merged");
    assert_eq!(h.task_status(plan_id), "approved");
    assert_eq!(h.agent("codex-2", "current_task"), None);
    assert_eq!(h.git(&["rev-parse", "HEAD"]), main_before_plan);
    has!(
        out,
        "Removed worker codex-2's worktree and branch agent/codex-2."
    );
    assert!(!codex_dir.exists(), "accepted planner was cleaned up");
    let decision = read(h.repo.join(".agent-bus/logs/reviews.jsonl"))
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|entry| entry["task_id"] == plan_id && entry["decision"] == "approved")
        .unwrap();
    assert_eq!(decision["merged"], false);
    assert_eq!(decision["check"], "none");

    let production_before = read(h.repo.join("app.js"));
    call!(lead, "delegate_task", {"role":"tester","worker":"codex-2","title":"Independent subtraction tests","brief":"Write an automated test of positive-input subtraction without changing production code.","acceptance":[{"text":"Independent subtraction test passes","cmd":"node role.test.mjs"}]});
    let test_id: i64 = h.agent("codex-2", "current_task").unwrap().parse().unwrap();
    assert_eq!(
        h.db()
            .query_row("SELECT kind FROM tasks WHERE id=?", [test_id], |r| r
                .get::<_, String>(0))
            .unwrap(),
        "test"
    );
    out = call!(same_kind, "get_task");
    has!(out, "Tester task: write or extend automated tests");
    has!(out, "Do not change production (non-test) code");
    out = call_err!(same_kind, "report_done", {"task_id":test_id,"summary":"Test is not written yet; acceptance must refuse.","verification":"The acceptance test is missing."});
    has!(out, "Not reported: Acceptance criterion");
    fs::write(codex_dir.join("role.test.mjs"), "import assert from 'node:assert/strict';\nimport { sub } from './app.js';\nassert.equal(sub(4, 1), 3);\n").unwrap();
    out = call!(same_kind, "report_done", {"task_id":test_id,"summary":"Added independent positive-input subtraction coverage.","verification":"node role.test.mjs: passed."});
    has!(out, "Acceptance commands: 1/1 passed");
    out = call!(lead, "approve_task", {"task_id":test_id,"commit_message":"Add independent subtraction tests"});
    has!(out, "merged");
    assert_eq!(h.task_status(test_id), "merged");
    assert_eq!(read(h.repo.join("app.js")), production_before);
    assert!(h.repo.join("role.test.mjs").is_file());

    step("A clean tester can report no_change without changing the real index");
    call!(lead, "delegate_task", {"role":"tester","worker":"codex-2","title":"Verify existing coverage","brief":"Verify the existing subtraction test already covers positive inputs; make no changes if satisfied."});
    let unchanged_id: i64 = h.agent("codex-2", "current_task").unwrap().parse().unwrap();
    call!(same_kind, "get_task");
    let index_path = h.sh("git", &["rev-parse", "--git-path", "index"], &codex_dir);
    let index_path = codex_dir.join(index_path.trim());
    let index = fs::read(&index_path).unwrap();
    call!(same_kind, "report_done", {"task_id":unchanged_id,"summary":"Existing subtraction coverage already satisfies the task.","verification":"node role.test.mjs: passed.","outcome":"no_change","remaining":"Ignore this detail for a no_change outcome."});
    assert_eq!(fs::read(index_path).unwrap(), index);
    assert_eq!(h.task_status(unchanged_id), "done");
    out = call!(lead, "get_task_diff", {"task_id":unchanged_id});
    has!(out, "Stop reason: no_change");
    lacks!(out, "Remaining:");
    assert!(h
        .db()
        .query_row(
            "SELECT stop_detail IS NULL FROM tasks WHERE id = ?",
            [unchanged_id],
            |r| r.get::<_, bool>(0)
        )
        .unwrap());
    has!(out, "(empty patch)");
    out = call!(lead, "approve_task", {"task_id":unchanged_id,"merge":false});
    assert_eq!(h.task_status(unchanged_id), "approved");
    lacks!(out, "Removed worker");
    assert!(codex_dir.exists(), "merge=false preserves the worktree");

    for action in ["cancel_task", "stop_worker"] {
        call!(lead, "delegate_task", {"role":"planner","worker":"codex-2","title":"Cancelled planning","brief":"Inspect the code without making changes, then wait for cancellation."});
        let id: i64 = h.agent("codex-2", "current_task").unwrap().parse().unwrap();
        fs::write(
            codex_dir.join("discard-plan-edit"),
            "discard on cancellation",
        )
        .unwrap();
        let args = if action == "cancel_task" {
            json!({"task_id":id})
        } else {
            json!({"worker":"codex-2"})
        };
        tool(&lead, action, args, false).await;
        assert_eq!(h.task_status(id), "cancelled");
        assert_eq!(
            h.db()
                .query_row("SELECT stop_reason FROM tasks WHERE id = ?", [id], |r| {
                    r.get::<_, String>(0)
                })
                .unwrap(),
            "cancelled"
        );
        assert_eq!(h.agent("codex-2", "current_task"), None);
        assert_eq!(
            h.sh("git", &["branch", "--show-current"], &codex_dir)
                .trim(),
            "agent/codex-2"
        );
        assert!(h
            .sh("git", &["status", "--porcelain"], &codex_dir)
            .trim()
            .is_empty());
    }
    step("Merged approval cleans the implementer and its idle reviewer");
    call!(lead, "request_review", {"task_id":1,"agent":"claude"});
    call!(reviewer, "get_task");
    call!(reviewer, "report_review", {"verdict":"approve","summary":"Final snapshot checked.","findings":[],"verification":"Inspected git diff HEAD^."});
    out = call!(lead, "approve_task", {"task_id":1});
    has!(out, "Task #1 → merged.");
    has!(
        out,
        "Removed worker codex-1's worktree and branch agent/codex-1."
    );
    has!(
        out,
        "Removed worker claude-1's worktree and branch agent/claude-1."
    );
    assert!(!implementation.exists());
    assert!(!reviewer_dir.exists());
    // codex-2's latest task was planning, so it is not a reviewer cleanup candidate.
    assert!(codex_dir.exists());
    same_kind.close().await.unwrap();
    reviewer.close().await.unwrap();
    worker.close().await.unwrap();
    lead.close().await.unwrap();
    write_db
        .execute(
            "UPDATE meta SET value = 'true' WHERE key = 'keep_worktrees'",
            [],
        )
        .unwrap();
    let kept = h.cli(&["down"]);
    assert!(kept.status.success());
    has!(stdout(&kept), "Worktrees are kept in .agent-bus/worktrees.");
    assert!(codex_dir.exists(), "session opt-out applies to down");
    write_db
        .execute(
            "UPDATE meta SET value = 'false' WHERE key = 'keep_worktrees'",
            [],
        )
        .unwrap();
    fs::write(codex_dir.join("keep-dirty"), "preserve uncommitted work").unwrap();
    let kept = h.cli(&["down"]);
    assert!(kept.status.success());
    has!(
        stdout(&kept),
        "Kept worker codex-2's worktree: its worktree has uncommitted changes."
    );
    assert!(codex_dir.join("keep-dirty").exists());
    fs::remove_file(codex_dir.join("keep-dirty")).unwrap();
    let cleaned = h.cli(&["down"]);
    assert!(cleaned.status.success());
    has!(
        stdout(&cleaned),
        "Removed worker codex-2's worktree and branch agent/codex-2."
    );
    assert!(!codex_dir.exists());
}
