#[cfg(target_os = "linux")]
mod manager;
#[cfg(target_os = "linux")]
mod scripts;
#[cfg(target_os = "linux")]
mod worker;
#[cfg(target_os = "linux")]
mod workspace;

#[cfg(target_os = "linux")]
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .map_err(|_| anyhow::anyhow!("TLS provider initialization failed"))?;
    worker::run().await
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("lvk-worker requires Linux");
    std::process::exit(1);
}
