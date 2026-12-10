use rusqlite::Connection;
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
};

#[test]
fn gemini_hooks_queue_notices_and_finish_fresh_turns_without_retry_output() {
    let dir = tempfile::tempdir().unwrap();
    let db = Connection::open(dir.path().join("bus.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
        INSERT INTO meta VALUES('root', '/repo'), ('main_branch', 'main');",
    )
    .unwrap();
    let tmux = dir.path().join("tmux");
    let capture = dir.path().join("typed");
    let fail = dir.path().join("fail");
    fs::write(
        &tmux,
        r#"#!/bin/bash
if [ "$1" = display-message ]; then
    printf '%s 0\n' "$4"
elif [ "$1" = send-keys ]; then
    if [ -e "$HOOK_FAIL" ]; then echo 'delivery failed' >&2; exit 1; fi
    printf '%s\0' "$@" >> "$HOOK_CAPTURE"
fi
"#,
    )
    .unwrap();
    fs::set_permissions(&tmux, fs::Permissions::from_mode(0o755)).unwrap();
    db.execute(
        "INSERT INTO meta VALUES('tmux_bin', ?)",
        [tmux.to_str().unwrap()],
    )
    .unwrap();
    let hook = |event: &str, agent: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_agent-bus"))
            .args(["hook", event, "--agent", agent])
            .env("AGENT_BUS_DIR", dir.path())
            .env("AGENT_BUS_ENTER_DELAY_MS", "1")
            .env("HOOK_CAPTURE", &capture)
            .env("HOOK_FAIL", &fail)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(br#"{"prompt_response":"Text-only response"}"#)
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
    };
    // Initializes the remaining schema and verifies worker errors stay silent and nonfatal.
    hook("gemini-worker-busy", "missing");
    db.execute_batch(
        "INSERT INTO agents(name, role, kind, status, pane_id)
        VALUES('gemini-1', 'worker', 'gemini', 'busy', '%1');
        INSERT INTO messages(from_agent, to_agent, kind, body)
        VALUES('lead', 'gemini-1', 'message', 'Read the update');",
    )
    .unwrap();
    let status = || {
        db.query_row(
            "SELECT status FROM agents WHERE name='gemini-1'",
            [],
            |row| row.get::<_, String>(0),
        )
        .unwrap()
    };
    hook("gemini-worker-stop", "gemini-1");
    assert_eq!(status(), "busy"); // Delivery claims the idle worker before queuing input.
    assert!(fs::read_to_string(&capture)
        .unwrap()
        .contains("[agent-bus] message from lead. Call read_inbox now."));
    assert!(db
        .query_row(
            "SELECT delivered_at IS NOT NULL AND read_at IS NULL FROM messages",
            [],
            |row| row.get::<_, bool>(0)
        )
        .unwrap());
    hook("gemini-worker-busy", "gemini-1");
    assert_eq!(status(), "busy");
    hook("gemini-worker-stop", "gemini-1");
    assert_eq!(status(), "idle"); // A text-only fresh turn still ends normally.
    db.execute("INSERT INTO messages(from_agent, to_agent, kind, body) VALUES('lead', 'gemini-1', 'message', 'Retry delivery')", []).unwrap();
    fs::write(&fail, "").unwrap();
    hook("gemini-worker-stop", "gemini-1");
    assert_eq!(status(), "idle");
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM messages WHERE delivered_at IS NULL",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    assert!(fs::read_to_string(dir.path().join("logs/hooks.log"))
        .unwrap()
        .contains("delivery failed"));
}
