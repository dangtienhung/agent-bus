use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

pub struct RunResult {
    pub ok: bool,
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Default)]
pub struct RunOptions<'a> {
    pub cwd: Option<&'a Path>,
    pub input: Option<&'a str>,
    /// Extra environment variables, merged over the process environment.
    pub env: Vec<(String, String)>,
}

/// Run a command (no shell). Spawn errors become ok=false, code=-1, stderr=error text.
pub fn run(cmd: &str, args: &[&str], opts: &RunOptions) -> RunResult {
    let mut command = Command::new(cmd);
    command
        .args(args)
        .envs(opts.env.iter().cloned())
        .stdin(if opts.input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = opts.cwd {
        command.current_dir(cwd);
    }
    let result = command.spawn().and_then(|mut child| {
        std::thread::scope(|scope| {
            if let (Some(input), Some(mut stdin)) = (opts.input, child.stdin.take()) {
                scope.spawn(move || {
                    let _ = stdin.write_all(input.as_bytes());
                });
            }
            child.wait_with_output()
        })
    });
    match result {
        Ok(output) => RunResult {
            ok: output.status.success(),
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        },
        Err(error) => RunResult {
            ok: false,
            code: -1,
            stdout: String::new(),
            stderr: error.to_string(),
        },
    }
}

pub fn must(cmd: &str, args: &[&str], opts: &RunOptions) -> anyhow::Result<String> {
    let result = run(cmd, args, opts);
    if !result.ok {
        let detail = if result.stderr.trim().is_empty() {
            result.stdout.trim()
        } else {
            result.stderr.trim()
        };
        anyhow::bail!(
            "{} {} failed ({}): {}",
            cmd,
            args.join(" "),
            result.code,
            detail
        );
    }
    Ok(result.stdout)
}

/// Single-quote a string for bash.
pub fn shq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// A JSON string literal is also a TOML basic string for the characters used here.
pub fn toml_str(s: &str) -> String {
    serde_json::to_string(s).expect("strings serialize to JSON")
}

pub fn which(bin: &str) -> bool {
    run(
        "bash",
        &["-c", &format!("command -v {}", shq(bin))],
        &RunOptions::default(),
    )
    .ok
}

pub fn resolve_bin(bin: &str) -> String {
    let result = run(
        "bash",
        &["-c", &format!("command -v {}", shq(bin))],
        &RunOptions::default(),
    );
    if result.ok {
        result.stdout.trim().to_owned()
    } else {
        bin.to_owned()
    }
}

/// Sleep ms, or less if cancel fires first.
pub async fn sleep(ms: u64, cancel: Option<&CancellationToken>) {
    let timer = tokio::time::sleep(Duration::from_millis(ms));
    if let Some(cancel) = cancel {
        tokio::select! { _ = timer => {}, _ = cancel.cancelled() => {} }
    } else {
        timer.await;
    }
}

pub struct ShellResult {
    pub ok: bool,
    pub code: Option<i32>,
    pub output: String,
    pub timed_out: bool,
    pub cancelled: bool,
}
pub struct ShellOptions<'a> {
    pub cwd: &'a Path,
    pub env: Vec<(String, String)>,
    pub timeout_ms: u64,
    pub cancel: Option<CancellationToken>,
    /// Default 20000.
    pub keep_chars: usize,
}

fn keep_tail(output: &mut String, keep: usize) {
    if keep == 0 {
        return; // Match JavaScript's slice(-0), which keeps the entire string.
    }
    if let Some((offset, _)) = output.char_indices().rev().nth(keep) {
        output.drain(..offset + output[offset..].chars().next().unwrap().len_utf8());
    }
}

/// After bash is gone, how long to keep reading output that is already in the pipes.
const DRAIN_MS: u64 = 250;

/// Run bash in its own process group; timeout/cancellation kills the whole group.
/// The call ends when bash does: a job it left running may keep the pipes open (and may have
/// left the group, out of reach of the kill), so end-of-file is not waited for beyond `DRAIN_MS`.
pub async fn run_shell(command: &str, opts: ShellOptions<'_>) -> ShellResult {
    let mut process = tokio::process::Command::new("bash");
    process
        .args(["-c", command])
        .current_dir(opts.cwd)
        .envs(opts.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: setpgid is async-signal-safe; no allocation or locks occur after fork.
    unsafe {
        process.pre_exec(|| {
            if libc::setpgid(0, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = match process.spawn() {
        Ok(child) => child,
        Err(error) => {
            let mut output = format!("\n{error}");
            keep_tail(&mut output, opts.keep_chars);
            return ShellResult {
                ok: false,
                code: None,
                output,
                timed_out: false,
                cancelled: opts
                    .cancel
                    .as_ref()
                    .is_some_and(CancellationToken::is_cancelled),
            };
        }
    };
    let pid = child.id().expect("spawned child has a PID") as i32;
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let mut out_buf = [0; 8192];
    let mut err_buf = [0; 8192];
    let mut out_done = false;
    let mut err_done = false;
    let mut status = None;
    let mut output = String::new();
    let mut timed_out = false;
    let mut cancelled = opts
        .cancel
        .as_ref()
        .is_some_and(CancellationToken::is_cancelled);
    if cancelled {
        // SAFETY: negative PID addresses the child's dedicated process group.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    let timer = tokio::time::sleep(Duration::from_millis(opts.timeout_ms));
    tokio::pin!(timer);
    let cancel = async {
        match &opts.cancel {
            Some(token) => token.cancelled().await,
            None => std::future::pending::<()>().await,
        }
    };
    tokio::pin!(cancel);
    // Armed when bash exits; until then it never fires.
    let drain = tokio::time::sleep(Duration::from_secs(u32::MAX.into()));
    tokio::pin!(drain);
    while status.is_none() || !out_done || !err_done {
        tokio::select! {
            n = stdout.read(&mut out_buf), if !out_done => match n {
                Ok(0) | Err(_) => out_done = true,
                Ok(n) => output.push_str(&String::from_utf8_lossy(&out_buf[..n])),
            },
            n = stderr.read(&mut err_buf), if !err_done => match n {
                Ok(0) | Err(_) => err_done = true,
                Ok(n) => output.push_str(&String::from_utf8_lossy(&err_buf[..n])),
            },
            result = child.wait(), if status.is_none() => {
                status = Some(match result {
                    Ok(status) => status.code(),
                    Err(error) => { output.push_str(&format!("\n{error}")); None }
                });
                drain.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(DRAIN_MS));
            },
            _ = &mut drain, if status.is_some() => break,
            // Once bash has exited, its result stands: a late timer or cancel changes nothing.
            _ = &mut timer, if !timed_out && status.is_none() => {
                timed_out = true;
                // SAFETY: negative PID addresses the child's dedicated process group.
                unsafe { libc::kill(-pid, libc::SIGKILL); }
            },
            _ = &mut cancel, if !cancelled && status.is_none() => {
                cancelled = true;
                // SAFETY: negative PID addresses the child's dedicated process group.
                unsafe { libc::kill(-pid, libc::SIGKILL); }
            },
        }
        if output.chars().count() > opts.keep_chars.saturating_mul(2) {
            keep_tail(&mut output, opts.keep_chars);
        }
    }
    keep_tail(&mut output, opts.keep_chars);
    let code = status.flatten();
    ShellResult {
        ok: code == Some(0) && !timed_out && !cancelled,
        code,
        output,
        timed_out,
        cancelled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn quoting_survives_bash_round_trips() {
        for s in [
            "plain",
            "it's",
            "a b  c",
            "$HOME `id` $(id)",
            "'\"\\",
            "日本語 tiếng Việt",
        ] {
            let command = format!("printf '%s' {}", shq(s));
            let result = run("bash", &["-c", &command], &RunOptions::default());
            assert!(result.ok, "{}", result.stderr);
            assert_eq!(result.stdout, s);
        }
        assert_eq!(toml_str("a \"b\" \\c"), "\"a \\\"b\\\" \\\\c\"");
    }

    #[test]
    fn command_input_environment_and_errors() {
        let r = run(
            "bash",
            &["-c", "cat; printf '%s' \"$BUS_TEST\""],
            &RunOptions {
                input: Some("hello"),
                env: vec![("BUS_TEST".into(), "world".into())],
                ..Default::default()
            },
        );
        assert!(r.ok);
        assert_eq!(r.stdout, "helloworld");
        let r = run("/nonexistent-agent-bus-test", &[], &RunOptions::default());
        assert!(!r.ok && r.code == -1 && !r.stderr.is_empty());
        assert_eq!(
            must(
                "bash",
                &["-c", "echo oops >&2; exit 3"],
                &RunOptions::default()
            )
            .unwrap_err()
            .to_string(),
            "bash -c echo oops >&2; exit 3 failed (3): oops"
        );
        assert!(which("bash"));
        assert!(Path::new(&resolve_bin("bash")).is_absolute());
        assert_eq!(
            resolve_bin("nonexistent-agent-bus-test"),
            "nonexistent-agent-bus-test"
        );
    }

    #[tokio::test]
    async fn sleep_returns_early_on_cancel() {
        let token = CancellationToken::new();
        let t = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            t.cancel();
        });
        let start = Instant::now();
        sleep(10000, Some(&token)).await;
        sleep(10000, Some(&token)).await;
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    fn options(cwd: &Path) -> ShellOptions<'_> {
        ShellOptions {
            cwd,
            env: vec![],
            timeout_ms: 5000,
            cancel: None,
            keep_chars: 20000,
        }
    }

    #[tokio::test]
    async fn run_shell_exit_output_tail_and_spawn_failure() {
        let dir = tempfile::tempdir().unwrap();
        let r = run_shell("echo hello; echo oops >&2", options(dir.path())).await;
        assert!(r.ok && r.output.contains("hello") && r.output.contains("oops"));
        let r = run_shell(
            "seq 1 5000; exit 3",
            ShellOptions {
                keep_chars: 100,
                ..options(dir.path())
            },
        )
        .await;
        assert!(!r.ok && r.code == Some(3));
        assert!(r.output.len() <= 100 && r.output.trim_end().ends_with("5000"));
        let r = run_shell("echo never", options(&dir.path().join("missing"))).await;
        assert!(!r.ok && r.code.is_none() && !r.output.is_empty());
    }

    #[tokio::test]
    async fn run_shell_times_out_and_kills_the_group() {
        let dir = tempfile::tempdir().unwrap();
        let start = Instant::now();
        let r = run_shell(
            "sleep 30 & sleep 30; echo never",
            ShellOptions {
                timeout_ms: 300,
                ..options(dir.path())
            },
        )
        .await;
        assert!(r.timed_out && !r.ok && !r.output.contains("never"));
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn run_shell_returns_when_the_command_exits_even_if_a_job_keeps_the_pipes() {
        let dir = tempfile::tempdir().unwrap();
        // A check that leaves a background job behind has still finished, with its own exit code.
        let start = Instant::now();
        let r = run_shell("sleep 4 & echo started", options(dir.path())).await;
        assert!(r.ok && !r.timed_out, "{}", r.output);
        assert_eq!(r.code, Some(0));
        assert!(r.output.contains("started"));
        assert!(start.elapsed() < Duration::from_secs(2));
        // Output written just before the exit is still collected.
        let r = run_shell("sleep 4 & seq 1 20000; exit 3", options(dir.path())).await;
        assert_eq!(r.code, Some(3));
        assert!(r.output.trim_end().ends_with("20000"));
        // A job that left the process group survives the kill; the call must not wait for it.
        let start = Instant::now();
        let r = run_shell(
            "perl -MPOSIX -e 'setsid(); sleep 4' & sleep 30",
            ShellOptions {
                timeout_ms: 300,
                ..options(dir.path())
            },
        )
        .await;
        assert!(r.timed_out && !r.ok);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn run_shell_cancels_running_or_pre_cancelled_commands() {
        let dir = tempfile::tempdir().unwrap();
        let token = CancellationToken::new();
        let t = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            t.cancel();
        });
        let start = Instant::now();
        let r = run_shell(
            "sleep 30",
            ShellOptions {
                cancel: Some(token.clone()),
                ..options(dir.path())
            },
        )
        .await;
        assert!(r.cancelled && !r.ok);
        let r = run_shell(
            "sleep 30",
            ShellOptions {
                cancel: Some(token),
                ..options(dir.path())
            },
        )
        .await;
        assert!(r.cancelled && !r.ok);
        assert!(start.elapsed() < Duration::from_secs(5));
    }
    #[tokio::test]
    async fn pre_cancel_is_observed_even_for_an_immediate_exit() {
        let dir = tempfile::tempdir().unwrap();
        let token = CancellationToken::new();
        token.cancel();
        let r = run_shell(
            "true",
            ShellOptions {
                cancel: Some(token),
                ..options(dir.path())
            },
        )
        .await;
        assert!(r.cancelled && !r.ok);
        let r = run_shell(
            "printf hello",
            ShellOptions {
                keep_chars: 0,
                ..options(dir.path())
            },
        )
        .await;
        assert_eq!(r.output, "hello");
    }
}
