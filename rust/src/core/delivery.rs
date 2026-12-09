#![allow(dead_code, unused_variables)]

use crate::core::db::Message;
pub const LEAD: &str = "lead";
pub const BUS: &str = "agent-bus";
pub const STEER_KINDS: &[&str] = &["task_amended", "task_cancelled", "message"];
pub fn summarize(msgs: &[Message], for_lead: bool) -> String {
    todo!("Task 3")
}
pub async fn deliver(name: &str) -> anyhow::Result<bool> {
    todo!("Task 3")
}
