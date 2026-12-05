use std::time::Duration;

use tokio::{process::Command, time::timeout};

#[tokio::test]
async fn server_cli_finishes_before_initializing_the_instance() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().join("home");
    let instance = fixture.path().join("instance");
    let xdg = fixture.path().join("xdg");
    for (args, code, output) in [
        (&["--help"][..], 0, "Usage: server"),
        (
            &["--version"][..],
            0,
            concat!("server ", env!("CARGO_PKG_VERSION")),
        ),
        (&["--typo"][..], 2, "Unknown or extra argument"),
        (
            &["setup-token", "extra"][..],
            2,
            "Unknown or extra argument",
        ),
        (&["--version", "extra"][..], 2, "Unknown or extra argument"),
    ] {
        let result = timeout(
            Duration::from_secs(10),
            Command::new(env!("CARGO_BIN_EXE_server"))
                .args(args)
                .env_clear()
                .env("HOME", &home)
                .env("APPDATA", &home)
                .env("XDG_DATA_HOME", &xdg)
                .env("LVK_INSTANCE_DIR", &instance)
                .env("LVK_REQUIRE_ISOLATED_INSTANCE", "1")
                .env("LVK_DEV_EXTERNAL_FRONTEND", "1")
                .env("HOST", "127.0.0.1")
                .env("BACKEND_PORT", "0")
                .env("BROWSER", "true")
                .current_dir(fixture.path())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .unwrap_or_else(|_| panic!("{args:?} did not exit promptly"))
        .unwrap();
        assert_eq!(result.status.code(), Some(code), "{args:?}: {result:?}");
        let stream = if code == 0 {
            &result.stdout
        } else {
            &result.stderr
        };
        assert!(
            String::from_utf8_lossy(stream).contains(output),
            "{args:?}: {result:?}"
        );
        assert!(
            [&instance, &home, &xdg].iter().all(|path| !path.exists()),
            "{args:?} created storage"
        );
    }
}
