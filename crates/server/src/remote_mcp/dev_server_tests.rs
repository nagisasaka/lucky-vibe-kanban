use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::ensure;
use deployment::Deployment;
use serde_json::{Value, json};
use services::services::container::ContainerService;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use uuid::Uuid;

use super::dev_server::*;
use crate::DeploymentImpl;

#[tokio::test]
async fn dev_server_catalog_scopes_and_target_rejection() {
    let (remote, _, mut principal, target, _) = super::runtime_write_tests::fixture().await;
    let input = json!({"project_id":target.project_id,"workspace_id":target.workspace_id});
    assert!(
        call(&remote, &principal, "get_dev_server_status", input.clone())
            .await
            .is_err()
    );
    principal.scopes.insert("lvk:runtime:read".into());
    assert!(
        call(&remote, &principal, "control_dev_server", input.clone())
            .await
            .is_err()
    );
    assert_eq!(
        super::operation_scope("control_dev_server"),
        Some("lvk:runtime:execute")
    );
    assert!(super::operation_scopes("get_dev_server_status").is_none());
    let mut invalid = input;
    invalid["workspace_id"] = json!(Uuid::new_v4());
    assert!(
        call(&remote, &principal, "get_dev_server_status", invalid)
            .await
            .is_err()
    );
    for tool in tools() {
        let value = serde_json::to_value(tool).unwrap();
        assert_eq!(
            value["annotations"]["readOnlyHint"],
            value["name"] == "get_dev_server_status"
        );
    }
}

#[tokio::test]
async fn dev_server_projection_keeps_each_repository_failure_visible() -> anyhow::Result<()> {
    use db::models::execution_process::{
        CreateExecutionProcess, ExecutionProcess, ExecutionProcessRunReason, ExecutionProcessStatus,
    };
    use executors::actions::{
        ExecutorAction, ExecutorActionType,
        script::{ScriptContext, ScriptRequest, ScriptRequestLanguage},
    };
    let (remote, _, _, target, _) = super::runtime_write_tests::fixture().await;
    let mut ids = Vec::new();
    for dir in ["a", "b", "a"] {
        let id = Uuid::new_v4();
        ExecutionProcess::create(
            &remote.pool,
            &CreateExecutionProcess {
                session_id: target.session_id,
                run_reason: ExecutionProcessRunReason::DevServer,
                executor_action: ExecutorAction::new(
                    ExecutorActionType::ScriptRequest(ScriptRequest {
                        script: "fixture".into(),
                        language: ScriptRequestLanguage::Bash,
                        context: ScriptContext::DevServer,
                        working_dir: Some(dir.into()),
                    }),
                    None,
                ),
            },
            id,
            &[],
        )
        .await?;
        if dir == "b" {
            ExecutionProcess::update_completion(
                &remote.pool,
                id,
                ExecutionProcessStatus::Failed,
                Some(7),
            )
            .await?;
        }
        if ids.is_empty() {
            ExecutionProcess::update_completion(
                &remote.pool,
                id,
                ExecutionProcessStatus::Killed,
                None,
            )
            .await?;
        }
        ids.push(id);
    }
    let records =
        crate::routes::workspaces::dev_server::process_records(&remote.pool, target.workspace_id)
            .await?;
    ensure!(records.len() == 2);
    ensure!(records.iter().any(|p| p.id == ids[1]
        && p.status == ExecutionProcessStatus::Failed
        && p.exit_code == Some(7)));
    ensure!(
        records
            .iter()
            .any(|p| p.id == ids[2] && p.status == ExecutionProcessStatus::Running)
    );
    Ok(())
}

/// Run alone with a fresh task-owned instance and this checkout's MCP binary.
/// Exercises real managed script processes; the remote IdP is a mock.
#[tokio::test]
#[ignore = "requires fresh LVK_INSTANCE_DIR with devserver-fixture- prefix and built lvk-mcp"]
async fn isolated_dev_server_stdio_remote_and_ui() -> anyhow::Result<()> {
    let root = PathBuf::from(std::env::var("LVK_INSTANCE_DIR")?);
    ensure!(
        root.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("devserver-fixture-")
    );
    ensure!(
        !root.join("data/db.v2.sqlite").exists(),
        "fresh instance required"
    );
    let shutdown = tokio_util::sync::CancellationToken::new();
    let deployment = DeploymentImpl::new(shutdown.clone()).await?;
    let (mut remote, _, _, target, _) =
        super::runtime_write_tests::fixture_with_pool(deployment.db().pool.clone()).await;
    remote.runtime = Some(Arc::new(super::runtime_write::ExistingRuntime(
        deployment.clone(),
    )));
    let (_, auth, provider) = super::tests::fixture().await;
    let http = super::environment_tests::serve(remote.clone(), auth).await;
    let repo_root = root.join("fixture");
    std::fs::create_dir_all(&repo_root)?;
    for args in [
        vec!["init", "-b", "main"],
        vec!["config", "user.name", "Fixture"],
        vec!["config", "user.email", "fixture@localhost"],
        vec!["commit", "--allow-empty", "-m", "fixture"],
    ] {
        ensure!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(&repo_root)
                .status()?
                .success()
        );
    }
    let repo = db::models::repo::Repo::find_or_create(&deployment.db().pool, &repo_root, "fixture")
        .await?;
    db::models::workspace_repo::WorkspaceRepo::create_many(
        &deployment.db().pool,
        target.workspace_id,
        &[db::models::workspace_repo::CreateWorkspaceRepo {
            repo_id: repo.id,
            target_branch: "main".into(),
        }],
    )
    .await?;
    sqlx::query("UPDATE workspaces SET container_ref=? WHERE id=?")
        .bind(root.join("workspace").to_string_lossy().as_ref())
        .bind(target.workspace_id)
        .execute(&deployment.db().pool)
        .await?;
    let workspace =
        db::models::workspace::Workspace::find_by_id(&deployment.db().pool, target.workspace_id)
            .await?
            .unwrap();
    deployment
        .container()
        .ensure_container_exists(&workspace)
        .await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    deployment.client_info().set_server_addr(address).unwrap();
    let access =
        server_access::Access::from_env(deployment.db().pool.clone(), utils::assets::asset_dir())?;
    let (push, _) = crate::routes::web_push::WebPushRuntime::start(
        deployment.db().pool.clone(),
        access.clone(),
        utils::assets::asset_dir(),
        shutdown.clone(),
    )
    .await;
    let router = crate::routes::router(deployment.clone(), access, &push).await;
    let stop = shutdown.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move { stop.cancelled().await })
            .await
    });
    let result = async {
            let (_, catalog) = http.rpc("runtime","tools/list",json!({})).await;
            for name in ["control_dev_server","get_workspace"] {
                ensure!(catalog["result"]["tools"].as_array().unwrap().iter().any(|t|t["name"]==name));
            }
            let target_args = json!({"workspace_id":target.workspace_id,"section":"dev_server"});
            let start_args=|request:Uuid|json!({"workspace_id":target.workspace_id,"action":"start","request_id":request});
            for token in ["read-only","runtime-read"] {
                let (code,_) = http.rpc(token,"tools/call",json!({"name":"control_dev_server","arguments":start_args(Uuid::new_v4())})).await;
                ensure!(code==403,"scope boundary: {code}");
            }
            sqlx::query("UPDATE workspaces SET archived=1 WHERE id=?").bind(target.workspace_id).execute(&deployment.db().pool).await?;
            let archived=Uuid::new_v4();
            http.call("runtime","control_dev_server",start_args(archived)).await;
            ensure!(http.settle(archived).await["status"]=="failed");
            sqlx::query("UPDATE workspaces SET archived=0 WHERE id=?").bind(target.workspace_id).execute(&deployment.db().pool).await?;
            let initial = http.value("get_workspace",target_args.clone()).await;
            ensure!(initial["state"]=="stopped");
            let bad = http.call("runtime","get_workspace",json!({"section":"dev_server","project_id":Uuid::new_v4(),"workspace_id":target.workspace_id})).await;
            ensure!(bad["isError"]==true);
            let request = Uuid::new_v4();
            let input=start_args(request);
            http.call("runtime","control_dev_server",input.clone()).await;
            ensure!(http.settle(request).await["status"]=="failed","missing script must fail");
            sqlx::query("UPDATE repos SET dev_server_script='printf launch\\n >> launches; exec sleep 60' WHERE id=?").bind(repo.id).execute(&deployment.db().pool).await?;

            // Real stdio process and protocol, authenticated to the same UI manager.
            let binary = std::env::var("LVK_TEST_MCP_BINARY")?;
            let mut child = tokio::process::Command::new(binary).env("LVK_MCP_BACKEND_URL",format!("http://{address}")).env("LVK_MCP_TOKEN_FILE",utils::assets::asset_dir().join("access-internal.token")).current_dir(&root).kill_on_drop(true).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn()?;
            let mut stdin = child.stdin.take().unwrap();
            let mut lines=BufReader::new(child.stdout.take().unwrap()).lines();
            async fn rpc(stdin:&mut tokio::process::ChildStdin,lines:&mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,id:u32,method:&str,params:Value)->anyhow::Result<Value> {
                stdin.write_all(format!("{}\n",json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})).as_bytes()).await?;
                let line=tokio::time::timeout(Duration::from_secs(35),lines.next_line()).await??.ok_or_else(||anyhow::anyhow!("stdio closed"))?;
                let reply:Value=serde_json::from_str(&line)?;
                ensure!(reply.get("error").is_none(),"{reply}");
                Ok(reply["result"].clone())
            }
            rpc(&mut stdin,&mut lines,1,"initialize",json!({"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"managed-devserver-fixture","version":"1"}})).await?;
            stdin.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n").await?;
            let catalog=rpc(&mut stdin,&mut lines,2,"tools/list",json!({})).await?;
            for name in ["control_dev_server","get_workspace"] {ensure!(catalog["tools"].as_array().unwrap().iter().any(|t|t["name"]==name));}
            let key=Uuid::new_v4();
            let starting=tokio::time::Instant::now();
            let receipt=rpc(&mut stdin,&mut lines,3,"tools/call",json!({"name":"control_dev_server","arguments":start_args(key)})).await?;
            println!("stdio DevServer confirmed startup: {:?}", starting.elapsed());
            ensure!(receipt["isError"]!=true,"{receipt}");
            ensure!(receipt["structuredContent"]["status"]=="succeeded", "{receipt}");
            let saved=rpc(&mut stdin,&mut lines,6,"tools/call",json!({"name":"get_operation","arguments":{"request_id":key}})).await?;
            ensure!(saved["structuredContent"]["operation_id"]==receipt["structuredContent"]["operation_id"]);
            let started=&receipt["structuredContent"]["result"];
            ensure!(started["accepted"]==true && started["state"]=="running","{started}");
            let id=started["processes"][0]["process_id"].clone();
            let observed=http.value("get_workspace",target_args.clone()).await;
            ensure!(observed["processes"][0]["process_id"]==id,"shared state");
            let workspace=db::models::workspace::Workspace::find_by_id(&deployment.db().pool,target.workspace_id).await?.unwrap();
            let axum::Json(ui_response)=crate::routes::workspaces::execution::start_dev_server(axum::Extension(workspace),axum::extract::State(deployment.clone())).await?;
            ensure!(serde_json::to_value(ui_response)?["data"][0]["id"]==id,"UI duplicate start must reuse");
            // Model the manager's terminal-row-before-cleanup window.
            let process_id:Uuid=serde_json::from_value(id.clone())?;
            db::models::execution_process::ExecutionProcess::update_completion(&deployment.db().pool,process_id,db::models::execution_process::ExecutionProcessStatus::Killed,None).await?;
            ensure!(http.value("get_workspace",target_args.clone()).await["state"]=="stopping_or_unconfirmed");
            let blocked=Uuid::new_v4();
            http.call("runtime","control_dev_server",start_args(blocked)).await;
            ensure!(http.settle(blocked).await["status"]=="failed","unsettled cleanup must block new starts");
            let token=std::fs::read_to_string(utils::assets::asset_dir().join("access-internal.token"))?;
            let response=reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build()?.post(format!("http://{address}/api/execution-processes/{process_id}/stop")).header("x-lvk-internal-token",token.trim()).header("x-lvk-csrf","local").send().await?;
            ensure!(response.status().is_success(),"UI stop route failed");

            let a=Uuid::new_v4(); let b=Uuid::new_v4();
            let (ra,rb)=tokio::join!(http.value("control_dev_server",start_args(a)),http.value("control_dev_server",start_args(b)));
            ensure!(ra["operation_id"]!=Value::Null && rb["operation_id"]!=Value::Null);
            ensure!(ra["status"]=="succeeded" && rb["status"]=="succeeded");
            let after=http.value("get_workspace",target_args.clone()).await;
            ensure!(after["processes"].as_array().unwrap().len()==1 && after["processes"][0]["process_id"]!=id,"duplicate start must reuse");
            ensure!(after["state"]=="running" && after["partial"]==false, "{after}");
            let second_root = root.join("second-repo");
            std::fs::create_dir(&second_root)?;
            let second = db::models::repo::Repo::find_or_create(&deployment.db().pool, &second_root, "second-repo").await?;
            db::models::workspace_repo::WorkspaceRepo::create_many(&deployment.db().pool, target.workspace_id,
                &[db::models::workspace_repo::CreateWorkspaceRepo {repo_id:second.id, target_branch:"main".into()}]).await?;
            sqlx::query("UPDATE repos SET dev_server_script='exec sleep 60' WHERE id=?").bind(second.id).execute(&deployment.db().pool).await?;
            let partial = http.call("runtime", "control_dev_server", start_args(Uuid::new_v4())).await;
            let evidence = &partial["structuredContent"];
            ensure!(partial["isError"]==true && evidence["status"]=="failed" && evidence["error"]["outcome"]=="failed", "{partial}");
            ensure!(evidence["result"]["partial"]==true && evidence["result"]["processes"].as_array().unwrap().len()==2, "{evidence}");
            let partial_status = http.value("get_workspace",target_args.clone()).await;
            ensure!(partial_status["state"]=="running_unconfirmed" && partial_status["partial"]==true, "{partial_status}");
            ensure!(partial_status["processes"].as_array().unwrap().len()==1, "{partial_status}");
            let ui_client = reqwest::Client::new();
            let ui_start_url = format!("http://{address}/api/workspaces/{}/managed-dev-server/start?project_id={}",target.workspace_id,target.project_id);
            let ui_start = || ui_client.post(&ui_start_url)
                .header("x-lvk-internal-token",token.trim()).header("x-lvk-csrf","local");
            let ui_partial: Value = ui_start().send().await?.error_for_status()?.json().await?;
            ensure!(ui_partial["data"]["state"]=="start_failed"
                && ui_partial["data"]["partial"]==true
                && ui_partial["data"]["processes"]==evidence["result"]["processes"], "{ui_partial}");
            sqlx::query("UPDATE repos SET dev_server_script=NULL WHERE id IN (?,?)")
                .bind(repo.id).bind(second.id).execute(&deployment.db().pool).await?;
            let unconfigured = http.value("get_workspace",target_args.clone()).await;
            ensure!(unconfigured["state"]=="running" && unconfigured["partial"]==false, "{unconfigured}");
            let ui_reuse: Value = ui_start().send().await?.error_for_status()?.json().await?;
            ensure!(ui_reuse["data"]["state"]=="running" && ui_reuse["data"]["accepted"]==true
                && ui_reuse["data"]["processes"][0]["process_id"]==after["processes"][0]["process_id"], "{ui_reuse}");
            let reused = http.value("control_dev_server",start_args(Uuid::new_v4())).await;
            ensure!(reused["status"]=="succeeded" && reused["result"]["state"]=="running"
                && reused["result"]["processes"]==ui_reuse["data"]["processes"], "{reused}");
            let stop_request=Uuid::new_v4();
            let stop_args=json!({"action":"stop","workspace_id":target.workspace_id,"request_id":stop_request});
            let stopping=tokio::time::Instant::now();
            let stop_receipt=http.value("control_dev_server",stop_args.clone()).await;
            println!("remote DevServer confirmed stop: {:?}", stopping.elapsed());
            ensure!(stop_receipt["status"]=="succeeded" && stop_receipt["result"]["state"]=="stopped");
            ensure!(http.value("control_dev_server",stop_args).await["operation_id"]==stop_receipt["operation_id"]);
            let stopped=rpc(&mut stdin,&mut lines,4,"tools/call",json!({"name":"get_workspace","arguments":target_args})).await?;
            let stopped:Value=serde_json::from_str(stopped["content"][0]["text"].as_str().unwrap())?;
            ensure!(stopped["state"]=="stopped" && stopped["process_tracking_settled"]==true,"{stopped}");
            let again=rpc(&mut stdin,&mut lines,5,"tools/call",json!({"name":"control_dev_server","arguments":{"action":"stop","workspace_id":target.workspace_id,"request_id":Uuid::new_v4()}})).await?;
            ensure!(again["isError"]!=true,"{again}");
            drop(stdin); child.wait().await?;
            let count:i64=sqlx::query_scalar("SELECT count(*) FROM execution_processes WHERE run_reason='devserver'").fetch_one(&deployment.db().pool).await?;
            ensure!(count==2,"duplicate start/status/stop must not create processes: {count}");

            // The second repo has no worktree. Spawn fails after the first script starts.
            sqlx::query("UPDATE repos SET dev_server_script='exec sleep 60' WHERE id IN (?,?)")
                .bind(repo.id).bind(second.id).execute(&deployment.db().pool).await?;
            let ui_failed: Value = ui_start().send().await?.error_for_status()?.json().await?;
            let result = &ui_failed["data"];
            ensure!(result["state"]=="start_failed" && result["partial"]==true && result["accepted"]==false
                && result["error"]["category"]=="internal" && result["error"]["outcome"]=="failed"
                && result["error"]["recovery"]=="inspect_state", "{ui_failed}");
            let stopped = http.value("control_dev_server",json!({"action":"stop","workspace_id":target.workspace_id,"request_id":Uuid::new_v4()})).await;
            ensure!(stopped["status"]=="succeeded" && stopped["result"]["state"]=="stopped", "{stopped}");
            let failing_start = start_args(Uuid::new_v4());
            let failed = http.call("runtime", "control_dev_server", failing_start.clone()).await;
            let receipt = &failed["structuredContent"];
            ensure!(failed["isError"]==true && receipt["status"]=="failed"
                && receipt["result"]["accepted"]==false && receipt["result"]["partial"]==true, "{failed}");
            let processes = receipt["result"]["processes"].as_array().unwrap();
            ensure!(processes.iter().any(|p|p["repository_id"]==json!(second.id)
                && p["confirmation"]=="failed" && p.get("process_id").is_none()), "{receipt}");
            let projected = http.value("get_workspace",json!({"workspace_id":target.workspace_id,"section":"dev_server"})).await;
            ensure!(projected["processes"].as_array().unwrap().iter().any(|p|p["status"]=="failed"), "{projected}");
            let replay = http.call("runtime", "control_dev_server", failing_start).await;
            ensure!(replay["structuredContent"]["operation_id"]==receipt["operation_id"], "{replay}");
            let retry = http.call("runtime", "control_dev_server", start_args(Uuid::new_v4())).await;
            ensure!(retry["isError"]==true && retry["structuredContent"]["result"]["processes"]==receipt["result"]["processes"], "{retry}");
            let count:i64=sqlx::query_scalar("SELECT count(*) FROM execution_processes WHERE run_reason='devserver'").fetch_one(&deployment.db().pool).await?;
            ensure!(count==6,"start after partial spawn failure must reuse the running process: {count}");
            sqlx::query("DELETE FROM workspace_repos WHERE workspace_id=? AND repo_id=?")
                .bind(target.workspace_id).bind(second.id).execute(&deployment.db().pool).await?;

            let stopped = http.value("control_dev_server",json!({"action":"stop","workspace_id":target.workspace_id,"request_id":Uuid::new_v4()})).await;
            ensure!(stopped["status"]=="succeeded" && stopped["result"]["state"]=="stopped", "{stopped}");
            if matches!(std::env::var("LVK_DEV_SERVER_REAL_AGENT").as_deref(),Ok("1"|"approval")) {
                let approval_only=std::env::var("LVK_DEV_SERVER_REAL_AGENT").as_deref()==Ok("approval");
                use executors::{profile::ExecutorConfig,executors::BaseCodingAgent};
                // The seeded fixture run belongs to no provider process.
                sqlx::query("UPDATE agent_runs SET status='succeeded' WHERE id=?").bind(target.agent_run_id).execute(&deployment.db().pool).await?;
                let session=db::models::session::Session::create(&deployment.db().pool,&db::models::session::CreateSession{executor:Some("CODEX".into()),name:Some("DevServer stdio acceptance".into())},Uuid::new_v4(),target.workspace_id).await?;
                let prompt=format!("隔離Workspaceの標準lvk MCPで get_workspace(section=dev_server, workspace_id={}) を使い、現在の状態を報告してください。起動・停止・設定変更は不要です。",target.workspace_id);
                let run=crate::routes::sessions::start_coding_agent_execution_for_session(&deployment,session,prompt,None,ExecutorConfig::new(BaseCodingAgent::Codex),None,None).await?;
                let run_id=run.agent_run_id;
                let outcome=tokio::time::timeout(Duration::from_secs(180),async {
                    loop {
                        let status:String=sqlx::query_scalar("SELECT status FROM agent_runs WHERE id=?").bind(run_id).fetch_one(&deployment.db().pool).await?;
                        if (approval_only && status=="awaiting_approval") || matches!(status.as_str(),"succeeded"|"failed"|"cancelled"|"crashed"|"audit_failed") {return anyhow::Ok(status);}
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }).await;
                if approval_only {
                    if !matches!(&outcome,Ok(Ok(status)) if status=="awaiting_approval") {
                        let _ = crate::routes::agent_runs::dispatch_control(&deployment,run_id,super::runtime_write::identity(Uuid::new_v4(),"fixture-timeout-cleanup".into()),executors::runtime::AgentRunPortCommand::Cancel{reason:"bounded approval reachability fixture timed out or ended".into()}).await;
                    }
                    ensure!(matches!(&outcome,Ok(Ok(status)) if status=="awaiting_approval"),"real agent never reached formal approval wait: {outcome:?}");
                    let raw:Vec<String>=sqlx::query_scalar("SELECT event_envelope FROM agent_events WHERE agent_run_id=? ORDER BY sequence").bind(run_id).fetch_all(&deployment.db().pool).await?;
                    let events:Vec<Value>=raw.iter().map(|v|serde_json::from_str(v).unwrap()).collect();
                    let approval=events.iter().find(|e|e["payload"]["type"]=="approval_requested").ok_or_else(||anyhow::anyhow!("approval event missing"))?;
                    let a=&approval["payload"]["data"];
                    let call=events.iter().find(|e|e["payload"]["type"]=="tool_call" && e["payload"]["data"]["tool_call_id"]==a["tool_call_id"]).ok_or_else(||anyhow::anyhow!("approval not bound to actual MCP item"))?;
                    ensure!(a["tool_name"].as_str().is_some_and(|name|name.contains("lvk") && name.contains("get_workspace") && name.contains("one call only")));
                    ensure!(!events.iter().any(|e|e["payload"]["type"]=="approval_resolved"),"approval answered without user");
                    let evidence=json!({"agent_run_id":run_id,"state":"awaiting_approval","approval_event":approval,"bound_tool_event":call,"verification":"Formal canonical UI approval input reached; no human response submitted. Browser rendering and accepted tool execution remain unverified."});
                    std::fs::write(root.join("approval-reachability.json"),serde_json::to_vec_pretty(&evidence)?)?;
                    let _ = crate::routes::agent_runs::dispatch_control(&deployment,run_id,super::runtime_write::identity(Uuid::new_v4(),"fixture-cleanup".into()),executors::runtime::AgentRunPortCommand::Cancel{reason:"approval reachability fixture finished; no user approval impersonated".into()}).await?;
                    tokio::time::timeout(Duration::from_secs(30),async {
                        loop {let state:String=sqlx::query_scalar("SELECT status FROM agent_runs WHERE id=?").bind(run_id).fetch_one(&deployment.db().pool).await?;if matches!(state.as_str(),"cancelled"|"failed"|"crashed"|"audit_failed") {return anyhow::Ok(());}tokio::time::sleep(Duration::from_millis(100)).await;}
                    }).await??;
                    println!("PASS real LVK Codex requested formal one-call MCP approval; no permission response sent; run cancelled for fixture cleanup; agent_run_id={run_id}");
                } else {
                if !matches!(&outcome,Ok(Ok(status)) if status=="succeeded") {
                    let _=crate::routes::agent_runs::dispatch_control(&deployment,run_id,super::runtime_write::identity(Uuid::new_v4(),"fixture-cleanup".into()),executors::runtime::AgentRunPortCommand::Cancel{reason:"fixture cleanup".into()}).await;
                }
                ensure!(outcome??=="succeeded","real agent failed");
                let events:Vec<String>=sqlx::query_scalar("SELECT event_envelope FROM agent_events WHERE agent_run_id=?").bind(run_id).fetch_all(&deployment.db().pool).await?;
                let completed = events.iter().filter_map(|e|serde_json::from_str::<Value>(e).ok()).any(|e| {
                    let call=&e["payload"]["data"];
                    e["payload"]["type"]=="tool_call" && call["tool_name"].as_str().is_some_and(|name| name.contains("lvk") && name.contains("get_workspace")) && call["status"]=="succeeded" && call["result"].to_string().contains("stopped")
                });
                ensure!(completed,"real agent did not successfully observe stopped through fixture stdio");
                println!("PASS real LVK Codex Session via agent-process-host called stdio get_workspace(section=dev_server); agent_run_id={run_id}");
                }
            }
            println!("PASS real stdio catalog/start/status/stop; remote HTTP catalog/scope/target/receipt/concurrent-start/shared-state; two cold starts, partial spawn failure with no duplicate on replay/retry, and cleanup settled");
            anyhow::Ok(())
        }.await;
    // Always clean up our fixture's managed scripts before cancelling the host.
    let cleanup = crate::routes::workspaces::dev_server::request_change(
        &deployment,
        target.project_id,
        target.workspace_id,
        false,
    )
    .await;
    shutdown.cancel();
    server.await??;
    provider.abort();
    cleanup?;
    result
}
