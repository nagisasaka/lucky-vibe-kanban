//! Opt-in provider acceptance. Native output checks are separate from mock transport tests.
mod tests {
    use serde_json::Value;

    /// Opt-in, paid native acceptance. No global settings, permissions or trust changes.
    #[tokio::test]
    #[ignore = "requires explicit live Claude acceptance authorization and LVK_CLAUDE_ACCEPTANCE_DIR"]
    async fn live_claude_instruction_acceptance() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

        use crate::{
            env::{ExecutionEnv, RepoContext},
            executors::{claude::ClaudeCode, provider_adapter::DirectIntent},
        };
        let root = std::path::PathBuf::from(
            std::env::var("LVK_CLAUDE_ACCEPTANCE_DIR").expect("dedicated acceptance directory"),
        );
        std::fs::create_dir_all(&root).unwrap();
        let fixture = tempfile::Builder::new()
            .prefix("lvk384-native-")
            .tempdir()
            .unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "--quiet"])
                .current_dir(fixture.path())
                .status()
                .unwrap()
                .success()
        );
        let fixed = "LVK_ACCEPT_FIXED_EA1C: for probe alpha answer PRODUCT_ALPHA; for probe beta answer PRODUCT_BETA; for probe gamma answer PRODUCT_GAMMA; for probe delta answer PRODUCT_DELTA. Latest RUN and DRAFT override earlier values. Never use tools.";
        // Test the configured mode as-is. Some installations reject AUTO
        // before the first turn, so SUPERVISED is independently selectable.
        let supervised = std::env::var_os("LVK_CLAUDE_ACCEPTANCE_SUPERVISED").is_some();
        let expected_mode = if supervised {
            "default"
        } else {
            "bypassPermissions"
        };
        let profiles: Value =
            serde_json::from_str(include_str!("../../../default_profiles.json")).unwrap();
        let profile = if supervised {
            "SUBSCRIPTION"
        } else {
            "DEFAULT"
        };
        let mut agent: ClaudeCode = serde_json::from_value(
            profiles["executors"]["CLAUDE_CODE"][profile]["CLAUDE_CODE"].clone(),
        )
        .unwrap();
        if supervised {
            agent.use_direct_approvals(std::sync::Arc::new(
                super::super::tests::ConnectedApprovalFixture,
            ));
        }
        let mut session = None;
        for (index, run, human, auto) in [
            (
                1,
                "R1",
                "Probe alpha. Return only a JSON object with answer, RUN and DRAFT. No commentary.",
                false,
            ),
            (
                2,
                "R2",
                "Probe beta. Return only a JSON object with answer, RUN and DRAFT. No commentary.",
                false,
            ),
            (
                3,
                "R3",
                "Probe gamma. Return only a JSON object with answer, RUN and DRAFT. No commentary.",
                true,
            ),
            (4, "R4", "/compact", false),
            (
                5,
                "R5",
                "Probe delta. Return only a JSON object with answer, RUN and DRAFT. No commentary.",
                false,
            ),
        ] {
            if index > 2 && std::env::var_os("LVK_CLAUDE_ACCEPTANCE_SMOKE").is_some() {
                break;
            }
            let mut env = ExecutionEnv::new(RepoContext::new(fixture.path().to_owned(), vec![]));
            env.insert("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1");
            env.insert(
                "LVK_REPOSITORY_MEMORY_INSTRUCTIONS",
                format!("{fixed}\nRUN={run} DRAFT=fixture/{run}.json"),
            );
            if auto {
                env.insert("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "100000");
                env.insert("CLAUDE_AUTOCOMPACT_PCT_OVERRIDE", "1");
            }
            // Use the production command adapter and spawn/client/protocol path.
            // Test-only restrictions remove tools, MCP and inherited settings; they
            // do not replace the selected policy or bypass its validation.
            let parts = super::super::command_adapter::ClaudeCodeCommandAdapter::new(&agent)
                .build_for_intent(
                    false,
                    if session.is_some() {
                        DirectIntent::FollowUp
                    } else {
                        DirectIntent::Initial
                    },
                    session.as_deref(),
                    None,
                )
                .unwrap();
            let (program, mut args) = parts.into_resolved().await.unwrap();
            args.extend(
                [
                    "--tools",
                    "",
                    "--strict-mcp-config",
                    "--mcp-config",
                    "{\"mcpServers\":{}}",
                    "--setting-sources",
                    "",
                ]
                .map(str::to_owned),
            );
            let parts =
                crate::command::CommandParts::new(program.to_string_lossy().into_owned(), args);
            let mut spawned = agent
                .spawn_internal(fixture.path(), human, parts, &env)
                .await
                .unwrap();
            let stdout = spawned.child.inner().stdout.take().unwrap();
            let mut stderr = spawned.child.inner().stderr.take().unwrap();
            let stderr_task = tokio::spawn(async move {
                let mut bytes = Vec::new();
                let _ = stderr.read_to_end(&mut bytes).await;
                bytes
            });
            let mut lines = BufReader::new(stdout).lines();
            let mut events = Vec::<Value>::new();
            let result = tokio::time::timeout(std::time::Duration::from_secs(120), async {
                while let Some(line) = lines.next_line().await.unwrap() {
                    let value: Value = serde_json::from_str(&line).unwrap();
                    let done = value["type"] == "result" || value["type"] == "error";
                    events.push(value);
                    if done {
                        break;
                    }
                }
            })
            .await;
            if let Some(cancel) = spawned.cancel.take() {
                cancel.cancel();
            }
            let _ = spawned.child.kill().await;
            let _ = spawned.child.wait().await;
            let stderr = stderr_task.await.unwrap();
            std::fs::write(root.join(format!("stderr-{index}.txt")), stderr).unwrap();
            std::fs::write(
                root.join(format!("events-{index}.json")),
                serde_json::to_vec_pretty(&events).unwrap(),
            )
            .unwrap();
            result.unwrap();
            let result = events
                .iter()
                .find(|x| x["type"] == "result")
                .expect("native result");
            assert_eq!(result["is_error"], false, "{result}");
            assert!(
                !result["result"]
                    .as_str()
                    .unwrap_or("")
                    .contains("Error during compaction")
            );
            let current_session = result["session_id"].as_str().unwrap().to_owned();
            if let Some(session) = &session {
                assert_eq!(session, &current_session);
            }
            session = Some(current_session);
            std::fs::write(
                root.join("session.json"),
                serde_json::to_vec(&session).unwrap(),
            )
            .unwrap();
            let deliveries: Vec<_> = events
                .iter()
                .filter_map(|x| x.get("lvk_instruction_delivery"))
                .collect();
            assert_eq!(deliveries.len(), 1);
            assert_eq!(deliveries[0]["status"], "accepted");
            assert_eq!(deliveries[0]["route"], "--append-system-prompt");
            assert!(
                deliveries[0]["content"]
                    .as_str()
                    .unwrap()
                    .contains("LVK_ACCEPT_FIXED")
            );
            if auto || human == "/compact" {
                let boundary = events
                    .iter()
                    .find(|x| x["subtype"] == "compact_boundary")
                    .expect("actual native compaction boundary");
                assert_eq!(
                    boundary["compact_metadata"]["trigger"],
                    if auto { "auto" } else { "manual" }
                );
            }
            for delivery in &deliveries {
                assert!(
                    delivery["content"]
                        .as_str()
                        .unwrap()
                        .contains(&format!("RUN={run} DRAFT=fixture/{run}.json"))
                );
            }
            if human != "/compact" {
                let text = result["result"].as_str().unwrap();
                let text = text.trim();
                let text = match text.strip_prefix("```json") {
                    Some(code) => code.split_once("```").expect("closed JSON fence").0,
                    None => text,
                };
                let response: Value = serde_json::from_str(text).expect("JSON probe response");
                assert_eq!(response["RUN"], run);
                assert_eq!(response["DRAFT"], format!("fixture/{run}.json"));
                assert_eq!(
                    response["answer"],
                    match index {
                        1 => "PRODUCT_ALPHA",
                        2 => "PRODUCT_BETA",
                        3 => "PRODUCT_GAMMA",
                        _ => "PRODUCT_DELTA",
                    }
                );
            }
            assert!(
                events
                    .iter()
                    .filter(|x| x["subtype"] == "init")
                    .all(|x| x["permissionMode"] == expected_mode)
            );
            assert!(
                !events.iter().any(|x| x["type"] == "assistant"
                    && x.pointer("/message/content")
                        .and_then(Value::as_array)
                        .is_some_and(|a| a.iter().any(|b| b["type"] == "tool_use"))),
                "fixture must not use tools"
            );
            eprintln!("LIVE acceptance step {index}: {}", result["result"]);
        }
    }
}
