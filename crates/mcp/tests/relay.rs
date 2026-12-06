use std::{path::Path, process::Command};

#[test]
fn stdio_relay_against_loopback_http() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/test-lvk-mcp-relay.py");
    let status = Command::new("python3")
        .arg(script)
        .arg(env!("CARGO_BIN_EXE_lvk-mcp"))
        .status()
        .expect("run the relay HTTP fixture with python3");
    assert!(status.success(), "relay fixture exited with {status}");
}
