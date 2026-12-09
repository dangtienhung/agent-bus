pub mod commands;
pub mod core;
pub mod hooks;
pub mod infra;
pub mod mcp;
pub mod prompts;

#[tokio::main]
async fn main() {
    if matches!(std::env::args().nth(1).as_deref(), Some("--version" | "-v")) {
        println!("{}", env!("CARGO_PKG_VERSION"));
    } else {
        println!("not implemented yet");
    }
}
