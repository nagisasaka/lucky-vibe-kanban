use std::sync::atomic::Ordering;

use db::models::{
    session::{CreateSession, Session},
    workspace::{CreateWorkspace, Workspace},
};
use executors::runtime::{
    NativeAuditChannel, NativeAuditDirection, NativeAuditFrame, NativeAuditMetadata,
    NativeAuditWriter,
};
use serde_json::Value;
use tempfile::TempDir;

use super::{page::PAGE_BYTES, *};
use crate::remote_mcp::runtime_write_tests::{fixture, insert_run};

async fn create_run(remote: &Remote, project: Option<Uuid>) -> Uuid {
    let workspace = Uuid::new_v4();
    let session = Uuid::new_v4();
    let run = Uuid::new_v4();
    let pool = &remote.pool;
    Workspace::create(
        pool,
        &CreateWorkspace {
            branch: "fixture".into(),
            name: None,
        },
        workspace,
    )
    .await
    .unwrap();
    Session::create(
        pool,
        &CreateSession {
            executor: Some("CODEX".into()),
            name: None,
        },
        session,
        workspace,
    )
    .await
    .unwrap();
    if let Some(project) = project {
        let status = Uuid::new_v4();
        let issue = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'usage fixture','USAGE')")
            .bind(project)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order) VALUES(?,?,'Todo','blue',0)")
            .bind(status).bind(project).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) VALUES(?,?,1,'USAGE-1',?,'usage',0)")
            .bind(issue).bind(project).bind(status).execute(pool).await.unwrap();
        sqlx::query(
            "INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)",
        )
        .bind(workspace)
        .bind(project)
        .bind(issue)
        .execute(pool)
        .await
        .unwrap();
    }
    insert_run(pool, session, workspace, run).await;
    run
}

fn at(offset: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp(1_700_000_000 + offset, 0).unwrap()
}

async fn write_attempt(
    remote: &Remote,
    root: &TempDir,
    run: Uuid,
    number: i64,
    start: i64,
    messages: impl IntoIterator<Item = (NativeAuditChannel, Value)>,
) -> PathBuf {
    let (session, provider): (Uuid, String) =
        sqlx::query_as("SELECT session_id,provider_id FROM agent_runs WHERE id=?")
            .bind(run)
            .fetch_one(&remote.pool)
            .await
            .unwrap();
    let turn: Uuid = if number == 1 {
        let turn = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_turns(id,agent_run_id,request_id,intent,input_message) VALUES(?,?,?,'initial','{}')")
            .bind(turn).bind(run).bind(Uuid::new_v4()).execute(&remote.pool).await.unwrap();
        turn
    } else {
        sqlx::query_scalar("SELECT id FROM agent_turns WHERE agent_run_id=?")
            .bind(run)
            .fetch_one(&remote.pool)
            .await
            .unwrap()
    };
    let attempt = Uuid::new_v4();
    let correlation = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_run_attempts(id,agent_run_id,turn_id,request_id,idempotency_key,attempt_number,mode,transport,schema_version,payload_version,capability_snapshot,request_envelope,status,created_at,started_at,finished_at) VALUES(?,?,?,?,?,?,'launch','stdio_rpc',1,1,'{}','{}','succeeded',?,?,?)")
        .bind(attempt).bind(run).bind(turn).bind(Uuid::new_v4()).bind(attempt.to_string()).bind(number)
        .bind(at(start)).bind(at(start)).bind(at(start+8)).execute(&remote.pool).await.unwrap();

    let mut writer = NativeAuditWriter::create_in(
        root.path(),
        NativeAuditMetadata {
            session_id: session,
            agent_run_id: run,
            turn_id: turn,
            run_attempt_id: attempt,
            run_attempt_number: number as u32,
            provider_id: provider,
            runtime_profile_id: "fixture".into(),
            workspace_path: "/fixture".into(),
            runtime_version: None,
            protocol_version: None,
            adapter_version: "fixture".into(),
            mapper_version: "fixture".into(),
            created_at: at(start),
        },
    )
    .unwrap();
    for (index, (channel, value)) in messages.into_iter().enumerate() {
        let direction = if channel == NativeAuditChannel::Stdout {
            NativeAuditDirection::Output
        } else {
            NativeAuditDirection::Input
        };
        let frame = NativeAuditFrame::from_bytes(
            index as u64 + 1,
            at(start + 1),
            direction,
            channel,
            "application/json",
            correlation,
            value.to_string().as_bytes(),
        );
        writer.append_frame(frame).unwrap();
    }
    let mut manifest = writer.close().unwrap();
    manifest.closed_at = Some(at(start + 8));
    std::fs::write(
        root.path().join(&manifest.manifest_relative_path),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    sqlx::query("INSERT INTO native_audit_streams(id,session_id,agent_run_id,run_attempt_id,audit_schema_version,adapter_version,mapper_version,manifest_relative_path,frames_relative_path,first_sequence,last_sequence,final_checksum,integrity_status,created_at,closed_at) VALUES(?,?,?,?,1,'fixture','fixture',?,?,?,?,?,'complete',?,?)")
        .bind(Uuid::new_v4()).bind(session).bind(run).bind(attempt)
        .bind(&manifest.manifest_relative_path).bind(&manifest.frames_relative_path)
        .bind(manifest.first_sequence.map(|v|v as i64)).bind(manifest.last_sequence.map(|v|v as i64))
        .bind(&manifest.final_checksum).bind(at(start)).bind(at(start+8)).execute(&remote.pool).await.unwrap();
    root.path().join(&manifest.frames_relative_path)
}

fn codex_threads(count: u64) -> impl Iterator<Item = (NativeAuditChannel, Value)> {
    let initial = [
        (
            NativeAuditChannel::NativeInput,
            json!({"intent":"initial","provider_session":null}),
        ),
        (
            NativeAuditChannel::Stdout,
            json!({"method":"thread/started","params":{"thread":{"id":"p","model":"fixture-model"}}}),
        ),
        (
            NativeAuditChannel::Stdout,
            json!({"id":1,"result":{"thread":{"id":"p","model":"fixture-model"}}}),
        ),
    ];
    initial.into_iter().chain((0..count).flat_map(|index| {
        let id = format!("child-{index}");
        [
            (NativeAuditChannel::Stdout, json!({"method":"item/started","params":{"threadId":"p","item":{"type":"subAgentActivity","kind":"started","agentThreadId":id,"model":"fixture-model"}}})),
            (NativeAuditChannel::Stdout, json!({"method":"thread/tokenUsage/updated","params":{"threadId":id,"tokenUsage":{"total":{"inputTokens":3,"cachedInputTokens":1,"outputTokens":2,"totalTokens":5}}}})),
        ]
    }))
}

#[tokio::test]
async fn authorization_covers_the_entire_selection_before_audit_io() {
    let (mut remote, _, _, target, _) = fixture().await;
    let temp = TempDir::new().unwrap();
    let project = Uuid::new_v4();
    let foreign = create_run(&remote, Some(project)).await;
    let standalone = create_run(&remote, None).await;
    write_attempt(&remote, &temp, target.agent_run_id, 1, 0, codex_threads(1)).await;
    let root = || AuditRoot::from(temp.path().to_path_buf());
    for denied in [foreign, Uuid::new_v4()] {
        let audit = root();
        let reads = audit.reads.clone();
        let error = call_in_root(
            &remote,
            json!({"run_ids":[target.agent_run_id,denied]}),
            audit,
        )
        .await
        .unwrap_err();
        assert_eq!(
            errors::diagnostic(&error, false).category,
            Category::NotFound
        );
        assert_eq!(reads.load(Ordering::Relaxed), 0);
    }
    std::sync::Arc::make_mut(&mut remote.config)
        .project_ids
        .insert(project);
    write_attempt(&remote, &temp, foreign, 1, 0, codex_threads(1)).await;
    write_attempt(&remote, &temp, standalone, 1, 0, codex_threads(1)).await;
    let answer = call_in_root(
        &remote,
        json!({"run_ids":[target.agent_run_id,foreign,standalone]}),
        root(),
    )
    .await
    .unwrap();
    assert_eq!(
        answer["known_tokens"],
        json!({"input":9,"cached":3,"output":6})
    );
    let find = |id| {
        answer["streams"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["run_id"] == json!(id))
            .unwrap()
    };
    assert_eq!(
        find(target.agent_run_id)["workspace_id"],
        json!(target.workspace_id)
    );
    assert_eq!(find(foreign)["project_id"], json!(project));
    assert!(find(standalone)["project_id"].is_null());
}

#[tokio::test]
async fn large_request_pages_are_complete_and_stale_continuations_are_rejected() {
    let (mut remote, _, _, target, _) = fixture().await;
    let temp = TempDir::new().unwrap();
    let project = Uuid::new_v4();
    let foreign = create_run(&remote, Some(project)).await;
    std::sync::Arc::make_mut(&mut remote.config)
        .project_ids
        .insert(project);
    let paths = [
        write_attempt(
            &remote,
            &temp,
            target.agent_run_id,
            1,
            0,
            codex_threads(410),
        )
        .await,
        write_attempt(&remote, &temp, foreign, 1, 0, codex_threads(1)).await,
    ];
    let root = || temp.path().to_path_buf();
    let ids = [target.agent_run_id, foreign];
    let first = call_in_root(&remote, json!({"run_ids":ids}), root())
        .await
        .unwrap();
    assert_eq!(first["has_more"], true);
    let saved = first["next_cursor"].clone();
    let mut current = first;
    let mut threads = std::collections::BTreeSet::new();
    loop {
        assert!(serde_json::to_vec(&current).unwrap().len() <= PAGE_BYTES);
        assert_eq!(
            current["known_tokens"],
            json!({"input":1233,"cached":411,"output":822})
        );
        for row in current["streams"].as_array().unwrap() {
            assert!(threads.insert((row["run_id"].to_string(), row["thread_id"].to_string())));
        }
        if current["has_more"] == false {
            break;
        }
        current = call_in_root(
            &remote,
            json!({"run_ids":[ids[1],ids[0]],"cursor":current["next_cursor"]}),
            root(),
        )
        .await
        .unwrap();
    }
    assert_eq!(threads.len(), 411);
    assert_eq!(
        current["known_tokens_by_model"]["fixture-model"],
        current["known_tokens"]
    );
    assert!(current["next_cursor"].is_null());
    for (ids, cursor) in [
        (vec![ids[0]], saved.clone()),
        (ids.to_vec(), json!("malformed")),
    ] {
        assert!(
            call_in_root(&remote, json!({"run_ids":ids,"cursor":cursor}), root())
                .await
                .is_err()
        );
    }
    let mut restricted = remote.clone();
    std::sync::Arc::make_mut(&mut restricted.config)
        .project_ids
        .remove(&project);
    let audit = AuditRoot::from(root());
    let reads = audit.reads.clone();
    assert!(
        call_in_root(&restricted, json!({"run_ids":ids,"cursor":saved}), audit)
            .await
            .is_err()
    );
    assert_eq!(reads.load(Ordering::Relaxed), 0);

    // A damaged final frame must never publish the usage from earlier frames.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&paths[0])
        .unwrap();
    file.set_len(file.metadata().unwrap().len() - 1).unwrap();
    assert!(
        call_in_root(&remote, json!({"run_ids":ids,"cursor":saved}), root())
            .await
            .is_err()
    );
    let changed = call_in_root(&remote, json!({"run_ids":ids}), root())
        .await
        .unwrap();
    assert_eq!(changed["missing"][0]["reason"], "audit_integrity_failed");
    assert_eq!(
        changed["known_tokens"],
        json!({"input":3,"cached":1,"output":2})
    );
}

#[tokio::test]
async fn long_history_and_more_than_twenty_attempts_keep_verified_usage() {
    let (remote, _, _, target, _) = fixture().await;
    let root = TempDir::new().unwrap();
    // Select eleven Runs and 55 attempts in a single Session.
    let mut runs = vec![target.agent_run_id];
    for _ in 0..10 {
        let run = Uuid::new_v4();
        insert_run(&remote.pool, target.session_id, target.workspace_id, run).await;
        runs.push(run);
    }
    for (index, &run) in runs.iter().enumerate() {
        for number in 1..=5 {
            // Separate fresh child IDs so a prior audit cannot prove that a purported
            // fresh child already existed. The one selected stream with usage is first.
            let mut event = Vec::new();
            if index == 0 && number == 1 {
                event.extend(codex_threads(1));
            }
            write_attempt(
                &remote,
                &root,
                run,
                number,
                (index as i64 * 5 + number) * 10,
                event,
            )
            .await;
        }
    }
    let answer = call_in_root(&remote, json!({"run_ids":runs}), root.path().to_path_buf())
        .await
        .unwrap();
    assert_eq!(answer["streams"].as_array().unwrap().len(), 1);
    assert_eq!(answer["missing"].as_array().unwrap().len(), 54);
    assert_eq!(
        answer["known_tokens"],
        json!({"input":3,"cached":1,"output":2})
    );
}

#[tokio::test]
async fn claude_counts_audited_turn_usage_without_session_totals() {
    let (remote, _, _, target, _) = fixture().await;
    let root = TempDir::new().unwrap();
    let reference = |id| json!({"provider_session_id":id});
    let cases = [
        ("initial", Value::Null, "native", true),
        ("follow_up", reference("native"), "native", true),
        ("follow_up", reference("different"), "native", false),
        ("follow_up", reference("native"), "different", false),
        ("follow_up", Value::Null, "native", false),
    ];
    let mut runs = Vec::new();
    for (index, (intent, provider_session, result_session, attributed)) in
        cases.into_iter().enumerate()
    {
        let run = if index == 0 {
            target.agent_run_id
        } else {
            let run = Uuid::new_v4();
            insert_run(&remote.pool, target.session_id, target.workspace_id, run).await;
            run
        };
        runs.push((run, attributed));
        sqlx::query("UPDATE agent_runs SET provider_id='claude_code' WHERE id=?")
            .bind(run)
            .execute(&remote.pool)
            .await
            .unwrap();
        let result = json!({
            "type":"result","subtype":"success","is_error":false,"session_id":result_session,
            "usage":{"input_tokens":4,"cache_creation_input_tokens":1,"cache_read_input_tokens":3,"output_tokens":2},
            "modelUsage":{"opus":{"inputTokens":123000,"cacheCreationInputTokens":1,"cacheReadInputTokens":3000,"outputTokens":500}}
        });
        write_attempt(
            &remote,
            &root,
            run,
            1,
            index as i64 * 10,
            [
                (
                    NativeAuditChannel::NativeInput,
                    json!({
                        "intent":intent,"provider_session":provider_session,
                        "executor_config":{"executor":"CLAUDE_CODE"}
                    }),
                ),
                (
                    NativeAuditChannel::Stdout,
                    json!({
                        "type":"system","subtype":"init","session_id":"native"
                    }),
                ),
                (NativeAuditChannel::Stdout, result.clone()),
                (NativeAuditChannel::Stdout, result),
            ],
        )
        .await;
    }
    let ids = runs.iter().map(|(run, _)| run).collect::<Vec<_>>();
    let answer = call_in_root(&remote, json!({"run_ids":ids}), root.path().to_path_buf())
        .await
        .unwrap();
    let expected = json!({"input":16,"cached":6,"output":4});
    assert_eq!(answer["known_tokens"], expected);
    assert_eq!(answer["parent_known_tokens"], expected);
    assert_eq!(answer["known_tokens_by_model"], json!({"unknown":expected}));
    let streams = answer["streams"].as_array().unwrap();
    assert_eq!(streams.len(), 2);
    for (run, attributed) in runs {
        assert_eq!(
            streams.iter().any(|row| row["run_id"] == json!(run)),
            attributed
        );
        let reason = if attributed {
            "claude_model_usage_unverified"
        } else {
            "claude_run_usage_unverified"
        };
        assert!(
            answer["missing"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| { row["run_id"] == json!(run) && row["reason"] == reason })
        );
    }
}
