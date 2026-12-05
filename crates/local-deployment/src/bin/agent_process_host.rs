fn main() -> anyhow::Result<()> {
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next()) {
        (None, None) => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(local_deployment::process_host::run_from_stdin())
            .map_err(Into::into),
        (Some(command), None) if command == "runtime-payload" => {
            println!(
                "{}",
                serde_json::json!({"component": "agent-process-host", "protocol": 1})
            );
            Ok(())
        }
        _ => {
            anyhow::bail!("Unknown or extra argument. Usage: agent-process-host [runtime-payload]")
        }
    }
}
