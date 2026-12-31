//! BotSitter HTTP entry point; serves the generated API and `/mcp` on one
//! loopback listener.

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    botsitter_server::run_http().await
}
