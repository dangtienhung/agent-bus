#![allow(dead_code, unused_variables)]

use crate::infra::shell::RunResult;
use std::path::Path;

pub struct Tmux {
    socket: Option<String>,
    bin: String,
}
impl Tmux {
    pub fn new(socket: Option<String>, bin: String) -> Self {
        Self { socket, bin }
    } // implement now (trivial)
    pub fn run(&self, rest: &[&str]) -> RunResult {
        todo!("Task 2")
    }
    pub fn must(&self, rest: &[&str]) -> anyhow::Result<String> {
        todo!("Task 2")
    }
    pub fn has_session(&self, session: &str) -> bool {
        todo!("Task 2")
    }
    pub fn pane_alive(&self, pane: Option<&str>) -> bool {
        todo!("Task 2")
    }
    pub fn window_of(&self, pane: &str) -> anyhow::Result<String> {
        todo!("Task 2")
    }
    pub fn split(&self, target: &str, cwd: &Path, command: &str) -> anyhow::Result<String> {
        todo!("Task 2")
    }
    pub fn label(&self, pane: &str, name: &str) {
        todo!("Task 2")
    }
    pub async fn type_text(&self, pane: &str, text: &str) -> anyhow::Result<()> {
        todo!("Task 2")
    }
    pub fn capture(&self, pane: &str, lines: u32) -> String {
        todo!("Task 2")
    }
}
