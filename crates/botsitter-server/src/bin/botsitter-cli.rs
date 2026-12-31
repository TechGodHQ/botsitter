//! BotSitter command-line entry point.

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    botsitter_server::run_cli().await
}
