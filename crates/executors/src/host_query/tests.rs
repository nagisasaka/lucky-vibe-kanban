use std::{fs, os::unix::fs::PermissionsExt};

use super::*;

#[test]
fn requests_do_not_accept_paths_or_native_sessions() {
    for input in [
        json!({"kind":"usage","engine":"codex","session_id":"secret"}),
        json!({"kind":"models","engine":"codex","profile":"overwrite"}),
        json!({"kind":"models","engine":"claude_code","path":"/private"}),
    ] {
        assert!(serde_json::from_value::<Query>(input).is_err());
    }
    assert_eq!(version_number(b"codex-cli 0.12.4\n"), Some("0.12.4".into()));
    assert_eq!(
        version_number(b"2.1.345 (Claude Code)"),
        Some("2.1.345".into())
    );
    assert_eq!(version_number(b"secret-value"), None);
}

#[tokio::test]
async fn host_query_uses_target_profiles_and_only_requested_methods() {
    // Run the real default-profile loader in a child. The parent test process
    // can be running unrelated tests that use its own profile cache.
    let fixture = "LVK_HOST_QUERY_FIXTURE";
    let Some(root) = std::env::var_os(fixture) else {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        fs::create_dir(path.join("data")).unwrap();
        let profile = |engine: &str| {
            let exe = path.join(engine);
            fs::write(&exe, include_str!("../../tests/fixtures/host_query.py")).unwrap();
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
            json!({"DEFAULT":{(engine):{"base_command_override":shlex::try_quote(exe.to_str().unwrap()).unwrap(),
                  "env":{"PROFILE_SENTINEL":"secret-profile","LVK480_RECORD":path.join("models.log"),
                  "MODEL_FIXTURE":Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/run-selection")}}}})
        };
        let profiles =
            json!({"executors":{"CODEX":profile("CODEX"),"CLAUDE_CODE":profile("CLAUDE_CODE")}});
        fs::write(path.join("data/profiles.json"), profiles.to_string()).unwrap();
        fs::write(path.join("auth.json"), "secret-auth").unwrap();
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "host_query::tests::host_query_uses_target_profiles_and_only_requested_methods",
                    "--nocapture"
                ])
                .env("CODEX_HOME", path)
                .env("LVK_USAGE_FIXTURE", path)
                .env("LVK_USAGE_FIXTURE_MODE", "success")
                .env("LVK_INSTANCE_DIR", path)
                .env(fixture, path)
                .status()
                .unwrap()
                .success()
        );
        return;
    };
    let dir = Path::new(&root);
    let calls = || fs::read_to_string(dir.join("calls")).unwrap();
    let mode = |value: &str| fs::write(dir.join("mode"), value).unwrap();
    let status = || query(Query::Status);
    let models = |engine| query(Query::Models { engine });
    let usage = |engine| {
        query(Query::Usage {
            engine,
            include_usage: false,
        })
    };

    mode("missing_login");
    let result = status().await;
    for provider in ["codex", "claude_code"] {
        assert_eq!(result[provider]["installed"], true, "{result}");
        assert_eq!(
            result[provider]["authentication"], "unauthenticated",
            "{result}"
        );
    }
    assert_eq!(result["codex"]["version"], "0.0.4");
    assert_eq!(result["claude_code"]["version"], "0.0.6");
    assert!(!calls().contains("usage") && !calls().contains("models"));
    mode("unsupported");
    let result = status().await;
    for provider in ["codex", "claude_code"] {
        assert_eq!(
            result[provider]["authentication"], "unsupported",
            "{result}"
        );
        assert!(
            result[provider]["reason"]
                .as_str()
                .unwrap()
                .contains("update")
        );
    }
    assert!(!result.to_string().contains("secret"));
    let result = models(Provider::Codex).await;
    assert_eq!(result["status"], "unsupported", "{result}");
    assert!(!result.to_string().contains("secret"));
    mode("failed");
    let result = status().await;
    for provider in ["codex", "claude_code"] {
        assert_eq!(
            result[provider]["authentication"], "unavailable",
            "{result}"
        );
    }
    mode("success");
    fs::write(dir.join("calls"), "").unwrap();
    let result = usage(Provider::Codex).await;
    assert_eq!(result["account_context"], "worker_default");
    assert_eq!(
        result["result"]["quota"]["status"], "unsupported",
        "{result}"
    );
    assert!(!result.to_string().contains("secret"));
    assert_eq!(calls(), "CODEX usage\n");

    for engine in [Provider::Codex, Provider::ClaudeCode] {
        let result = models(engine).await;
        assert!(
            !result["models"]
                .as_array()
                .unwrap_or_else(|| panic!("{result}"))
                .is_empty()
        );
        assert!(!result.to_string().contains("secret"));
    }
    assert!(calls().contains("CODEX models\n") && calls().contains("CLAUDE_CODE models\n"));
    let result = status().await;
    assert!(!result.to_string().contains("secret"));
    for provider in ["codex", "claude_code"] {
        assert_eq!(
            result[provider]["authentication"], "authenticated",
            "{result}"
        );
    }
    fs::remove_file(dir.join("CODEX")).unwrap();
    let result = status().await;
    assert_eq!(
        result["codex"]["authentication"], "not_installed",
        "{result}"
    );
    assert_eq!(result["claude_code"]["authentication"], "authenticated");

    // The existing Claude control double accepts only official passive RPCs.
    fs::write(
        dir.join("CLAUDE_CODE"),
        include_str!("../../tests/fixtures/passive_usage.py"),
    )
    .unwrap();
    let result = query(Query::Usage {
        engine: Provider::ClaudeCode,
        include_usage: true,
    })
    .await;
    assert_eq!(result["result"]["quota"]["status"], "fresh", "{result}");
    assert_eq!(result["result"]["usage"]["status"], "unsupported");
    let frames = fs::read_to_string(dir.join("frames")).unwrap();
    assert!(frames.lines().any(|line| {
        let request = &serde_json::from_str::<Value>(line).unwrap()["request"];
        request["subtype"] == "get_usage" && request["skip_behaviors"] == true
    }));
    assert!(!result.to_string().contains("never-export"));
}
