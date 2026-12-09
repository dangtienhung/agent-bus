#![allow(dead_code, unused_variables)]

pub struct LeadPromptOpts<'a> {
    pub max_workers: u32,
    pub max_rounds: u32,
    pub main_branch: &'a str,
    pub check_cmd: Option<&'a str>,
}
pub fn lead_prompt(o: &LeadPromptOpts) -> String {
    todo!("Task 3")
}
