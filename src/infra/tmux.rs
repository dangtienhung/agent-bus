use crate::infra::shell::{must, run, sleep, RunOptions, RunResult};
use std::path::Path;

pub const PANE_BORDER_FORMAT: &str = " #{?@agent,#{@agent},#{pane_current_command}} ";

pub struct Tmux {
    socket: Option<String>,
    bin: String,
}
impl Tmux {
    pub fn new(socket: Option<String>, bin: String) -> Self {
        Self { socket, bin }
    }
    fn args<'a>(&'a self, rest: &[&'a str]) -> Vec<&'a str> {
        let mut args = Vec::new();
        if let Some(socket) = self.socket.as_deref().filter(|s| !s.is_empty()) {
            args.extend(["-S", socket]);
        }
        args.extend_from_slice(rest);
        args
    }
    pub fn run(&self, rest: &[&str]) -> RunResult {
        run(&self.bin, &self.args(rest), &RunOptions::default())
    }
    pub fn must(&self, rest: &[&str]) -> anyhow::Result<String> {
        must(&self.bin, &self.args(rest), &RunOptions::default())
    }
    pub fn has_session(&self, session: &str) -> bool {
        self.run(&["has-session", "-t", &format!("={session}")]).ok
    }
    pub fn pane_alive(&self, pane: Option<&str>) -> bool {
        let Some(pane) = pane.filter(|p| !p.is_empty()) else {
            return false;
        };
        let r = self.run(&[
            "display-message",
            "-p",
            "-t",
            pane,
            "#{pane_id} #{pane_dead}",
        ]);
        if !r.ok {
            return false;
        }
        let mut fields = r.stdout.trim().split(' ');
        fields.next() == Some(pane) && fields.next() != Some("1")
    }
    pub fn window_of(&self, pane: &str) -> anyhow::Result<String> {
        Ok(self
            .must(&["display-message", "-p", "-t", pane, "#{window_id}"])?
            .trim()
            .to_owned())
    }
    pub fn has_window(&self, session: &str, window: &str) -> bool {
        let result = self.run(&[
            "list-panes",
            "-t",
            &format!("={session}:={window}"),
            "-F",
            "#{window_id}",
        ]);
        result.ok && result.stdout.trim().starts_with('@')
    }
    pub fn spawn_in_window(
        &self,
        session: &str,
        window: &str,
        cwd: &Path,
        command: &str,
    ) -> anyhow::Result<String> {
        let target = format!("={session}:={window}");
        let id = if self.has_window(session, window) {
            self.must(&[
                "split-window",
                "-d",
                "-t",
                &target,
                "-c",
                &cwd.to_string_lossy(),
                "-P",
                "-F",
                "#{pane_id}",
                command,
            ])?
        } else {
            self.must(&[
                "new-window",
                "-d",
                "-n",
                window,
                "-t",
                &format!("={session}:"),
                "-c",
                &cwd.to_string_lossy(),
                "-P",
                "-F",
                "#{pane_id}",
                command,
            ])?
        };
        self.must(&[
            "set-window-option",
            "-t",
            &target,
            "pane-border-status",
            "top",
        ])?;
        self.must(&[
            "set-window-option",
            "-t",
            &target,
            "pane-border-format",
            PANE_BORDER_FORMAT,
        ])?;
        self.must(&["select-layout", "-t", &target, "tiled"])?;
        Ok(id.trim().to_owned())
    }
    pub fn split(&self, target: &str, cwd: &Path, command: &str) -> anyhow::Result<String> {
        let id = self
            .must(&[
                "split-window",
                "-h",
                "-d",
                "-t",
                target,
                "-c",
                &cwd.to_string_lossy(),
                "-P",
                "-F",
                "#{pane_id}",
                command,
            ])?
            .trim()
            .to_owned();
        let win = self.window_of(target)?;
        self.run(&["set-window-option", "-t", &win, "main-pane-width", "50%"]);
        self.run(&["select-layout", "-t", &win, "main-vertical"]);
        Ok(id)
    }
    pub fn respawn(&self, pane: &str, cwd: &Path, command: &str) -> anyhow::Result<()> {
        self.must(&[
            "respawn-pane",
            "-k",
            "-c",
            &cwd.to_string_lossy(),
            "-t",
            pane,
            command,
        ])?;
        Ok(())
    }
    pub fn pane_owned_by(&self, pane: &str, name: &str) -> bool {
        let result = self.run(&["display-message", "-p", "-t", pane, "#{pane_id} #{@agent}"]);
        result.ok && result.stdout.trim() == format!("{pane} {name}")
    }
    pub fn label(&self, pane: &str, name: &str) {
        self.run(&["set-option", "-p", "-t", pane, "@agent", name]);
    }
    pub async fn type_text(&self, pane: &str, text: &str) -> anyhow::Result<()> {
        let line = text
            .split('\n')
            .map(|line| {
                line.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
            })
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        self.must(&["send-keys", "-t", pane, "-l", &line])?;
        let delay = std::env::var("AGENT_BUS_ENTER_DELAY_MS")
            .map(|s| {
                let raw = s.trim_matches(|c: char| {
                    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
                });
                let radix = match raw.get(..2) {
                    Some("0x" | "0X") => Some(16),
                    Some("0o" | "0O") => Some(8),
                    Some("0b" | "0B") => Some(2),
                    _ => None,
                };
                let n = if let Some(radix) = radix {
                    u64::from_str_radix(&raw[2..], radix)
                        .map(|n| n as f64)
                        .unwrap_or(f64::NAN)
                } else {
                    raw.parse::<f64>().unwrap_or(f64::NAN)
                };
                // Node timers clamp invalid, nonpositive, or overflowing delays to 1 ms.
                if (1.0..=i32::MAX as f64).contains(&n) {
                    n as u64
                } else {
                    1
                }
            })
            .unwrap_or(700);
        sleep(delay, None).await;
        self.must(&["send-keys", "-t", pane, "Enter"])?;
        Ok(())
    }
    pub fn capture(&self, pane: &str, lines: u32) -> anyhow::Result<String> {
        self.must(&[
            "capture-pane",
            "-p",
            "-J",
            "-t",
            pane,
            "-S",
            &format!("-{lines}"),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::shell::shq;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn background_workers_create_then_split_an_exact_window_without_selecting_it() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls");
        let state = dir.path().join("window-exists");
        let bin = dir.path().join("fake-tmux");
        fs::write(
            &bin,
            format!(
                r##"#!/bin/sh
{{ printf '<%s>' "$@"; printf '\n'; }} >> {log}
case "$1" in
  list-panes) [ "$3" = '=session:=workers' ] || exit 1; if [ -f {state} ]; then echo '@1'; else exit 1; fi ;;
  new-window) touch {state}; echo '%2' ;;
  split-window) echo '%3' ;;
esac
"##,
                log = shq(&log.to_string_lossy()),
                state = shq(&state.to_string_lossy())
            ),
        )
        .unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        let tmux = Tmux::new(None, bin.to_string_lossy().into_owned());
        assert_eq!(
            tmux.spawn_in_window("session", "workers", dir.path(), "echo worker")
                .unwrap(),
            "%2"
        );
        assert_eq!(
            tmux.spawn_in_window("session", "workers", dir.path(), "echo worker")
                .unwrap(),
            "%3"
        );
        let calls = fs::read_to_string(log).unwrap();
        assert_eq!(
            calls
                .matches("<new-window><-d><-n><workers><-t><=session:>")
                .count(),
            1
        );
        assert_eq!(
            calls
                .matches("<split-window><-d><-t><=session:=workers>")
                .count(),
            1
        );
        assert_eq!(
            calls
                .matches("<select-layout><-t><=session:=workers><tiled>")
                .count(),
            2
        );
        assert!(
            calls.contains("<set-window-option><-t><=session:=workers><pane-border-status><top>")
        );
        assert!(calls.contains(&format!("<pane-border-format><{PANE_BORDER_FORMAT}>")));
        assert!(!calls.contains("<select-window>"));
    }

    #[test]
    fn pane_ownership_requires_matching_id_and_label() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("fake-tmux");
        fs::write(
            &bin,
            r##"#!/bin/sh
[ "$1" = display-message ] && [ "$5" = '#{pane_id} #{@agent}' ] || exit 1
case "$4" in
  %1) echo '%1 codex-1' ;;
  %2) echo '%2 other' ;;
  %3) echo '%3 ' ;;
  %4) echo '%1 codex-1' ;;
  *) exit 1 ;;
esac
"##,
        )
        .unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        let tmux = Tmux::new(None, bin.to_string_lossy().into_owned());
        assert!(tmux.pane_owned_by("%1", "codex-1"));
        assert!(!tmux.pane_owned_by("%2", "codex-1"));
        assert!(!tmux.pane_owned_by("%3", "codex-1"));
        assert!(!tmux.pane_owned_by("%4", "codex-1"));
        assert!(!tmux.pane_owned_by("%missing", "codex-1"));
    }

    #[tokio::test]
    async fn tmux_commands_keep_socket_literal_text_and_errors() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls");
        let bin = dir.path().join("fake-tmux");
        fs::write(
            &bin,
            format!(
                r##"#!/bin/sh
{{ printf '<%s>' "$@"; printf '\n'; }} >> {}
case "$*" in
  *%bad*) echo 'bad pane' >&2; exit 1 ;;
  *'split-window'*) echo '%2' ;;
  *'#{{window_id}}'*) echo '@1' ;;
  *'#{{pane_id}} #{{pane_dead}}'*) echo '%1 0' ;;
  *'capture-pane'*) printf 'captured\n' ;;
esac
"##,
                shq(&log.to_string_lossy())
            ),
        )
        .unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        let tmux = Tmux::new(
            Some("private socket".to_owned()),
            bin.to_string_lossy().into_owned(),
        );
        assert!(tmux.has_session("session"));
        assert!(!tmux.pane_alive(None));
        assert!(!tmux.pane_alive(Some("")));
        assert!(tmux.pane_alive(Some("%1")));
        assert!(!tmux.pane_alive(Some("%bad")));
        assert_eq!(tmux.window_of("%1").unwrap(), "@1");
        assert_eq!(tmux.split("%1", dir.path(), "echo worker").unwrap(), "%2");
        tmux.respawn("%1", dir.path(), "echo worker").unwrap();
        tmux.label("%1", "worker");
        tmux.type_text(
            "%1",
            "\u{feff}  hello\u{85}  world\n \n  $(literal); 'text' \n",
        )
        .await
        .unwrap();
        assert_eq!(tmux.capture("%1", 20).unwrap(), "captured\n");
        assert!(tmux
            .capture("%bad", 20)
            .unwrap_err()
            .to_string()
            .contains("bad pane"));
        let calls = fs::read_to_string(log).unwrap();
        assert!(calls
            .lines()
            .all(|line| line.starts_with("<-S><private socket>")));
        assert!(calls.contains("<has-session><-t><=session>"));
        assert!(calls.contains(&format!(
            "<respawn-pane><-k><-c><{}><-t><%1><echo worker>",
            dir.path().display()
        )));
        assert!(calls.contains("<set-window-option><-t><@1><main-pane-width><50%>"));
        assert!(calls.contains("<select-layout><-t><@1><main-vertical>"));
        assert!(calls.contains("<set-option><-p><-t><%1><@agent><worker>"));
        assert!(calls.contains("<send-keys><-t><%1><-l><hello\u{85}  world $(literal); 'text'>\n<-S><private socket><send-keys><-t><%1><Enter>"));
        assert!(calls.contains("<capture-pane><-p><-J><-t><%1><-S><-20>"));
        assert_eq!(
            Tmux::new(None, "tmux".to_owned()).args(&["list-panes"]),
            ["list-panes"]
        );
        assert_eq!(
            Tmux::new(Some(String::new()), "tmux".to_owned()).args(&["list-panes"]),
            ["list-panes"]
        );
    }
}
