#[tokio::main]
async fn main() -> anyhow::Result<()> {
    anyhow::ensure!(std::env::args_os().len() == 1, "lvk-mcp takes no arguments");
    mcp::stdio::run().await
}
