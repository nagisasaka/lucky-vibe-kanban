#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    use std::env;

    use anyhow::{Context, ensure};
    use tokio::runtime::{Builder, Runtime};

    let mut args = env::args_os().skip(1);
    match (args.next(), args.next()) {
        (Some(arg), None) if arg == "__aph" => {
            ensure!(
                env::var_os("LVK_INSTANCE_DIR").is_some(),
                "Missing Worker instance"
            );
            Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(local_deployment::process_host::run_from_stdin())?;
            Ok(())
        }
        (Some(arg), None) if arg == "__mcp" => Runtime::new()?.block_on(mcp::stdio::run()),
        (command, _) => {
            if command.is_some_and(|arg| arg == "register" || arg == "run")
                && env::var_os("LVK_REQUIRE_ISOLATED_INSTANCE").is_none()
            {
                // SAFETY: single-threaded process entry, before Tokio or any other
                // threads start. The APH inherits the same root. Managed Agent
                // children already have the isolation flag and must not default.
                unsafe {
                    if env::var_os("LVK_INSTANCE_DIR").is_none() {
                        let home = env::home_dir().context("Cannot determine Worker home")?;
                        env::set_var("LVK_INSTANCE_DIR", home.join(".local/share/lvk-worker"));
                    }
                    env::set_var("LVK_REQUIRE_ISOLATED_INSTANCE", "1");
                }
            }
            Runtime::new()?.block_on(execution_host::run_worker())
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("lvk-worker requires Linux");
    std::process::exit(1);
}
