use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt, path::PathBuf, process::Stdio};

use serde::Deserialize;
use serde_json::{Value, json};
use utils::{instance, mcp_error::Category};

use super::environment::{preflight, preflight_error};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Bundle {
    pub bundle: PathBuf,
}

pub(super) fn start(bundle: PathBuf) -> anyhow::Result<Value> {
    preflight!(
        Category::Validation,
        bundle.is_absolute(),
        "Bundle path must be absolute"
    );
    let instance = instance::explicit_instance_dir_read_only()
        .map_err(|error| preflight_error(error.into()))?
        .ok_or_else(|| super::errors::rejection(Category::Permission))?;
    let launch = instance.join("launch.json");
    preflight!(
        Category::Permission,
        !instance::default_instance_dir()
            .canonicalize()
            .is_ok_and(|stable| stable == instance)
            && std::env::var("HOST").as_deref() == Ok("127.0.0.1")
            && launch.is_file()
            && launch.canonicalize().is_ok_and(|path| path == launch),
        "Configured loopback developer instance required"
    );

    let log = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(instance.join("server.log"))
        .map_err(|error| preflight_error(error.into()))?;
    let stderr = log
        .try_clone()
        .map_err(|error| preflight_error(error.into()))?;
    let mut command = tokio::process::Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(include_str!("../../../../deploy/developer/switch/start.sh"))
        .args(["start.sh", "--instance"])
        .arg(&instance)
        .arg("--bundle")
        .arg(bundle)
        .current_dir(&instance)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(stderr);
    // setsid is async-signal-safe and separates the launcher from the old
    // server's session before the script signals it.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command
        .spawn()
        .map_err(|error| preflight_error(error.into()))?;
    Ok(json!({"accepted":true}))
}
