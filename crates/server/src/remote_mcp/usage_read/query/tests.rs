use std::sync::{Arc, Mutex, atomic::Ordering};

use db::models::{
    session::{CreateSession, Session},
    workspace::{CreateWorkspace, Workspace},
};
use executors::runtime::{
    CLAUDE_FRESH_SESSION_AUDIT_KEY, NativeAuditChannel, NativeAuditDirection, NativeAuditFrame,
    NativeAuditMetadata, NativeAuditWriter,
};
use serde_json::Value;
use tempfile::TempDir;

use super::{page::PAGE_BYTES, *};
use crate::remote_mcp::runtime_write_tests::{fixture, fixture_with_pool, insert_run};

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
    write_attempt_with_evidence(remote, root, run, number, start, messages, false).await
}

async fn write_attempt_with_evidence(
    remote: &Remote,
    root: &TempDir,
    run: Uuid,
    number: i64,
    start: i64,
    messages: impl IntoIterator<Item = (NativeAuditChannel, Value)>,
    mut fresh_launch: bool,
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
        let frame =
            if frame.channel == NativeAuditChannel::Stdout && std::mem::take(&mut fresh_launch) {
                mark_fresh(frame)
            } else {
                frame
            };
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

fn mark_fresh(frame: NativeAuditFrame) -> NativeAuditFrame {
    frame.with_metadata(Some(json!({(CLAUDE_FRESH_SESSION_AUDIT_KEY):true})))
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
    let mut pieces: Vec<_> = saved
        .as_str()
        .unwrap()
        .split('.')
        .map(str::to_owned)
        .collect();
    pieces[3] = (pieces[3].parse::<usize>().unwrap() - 1).to_string();
    let audit = AuditRoot::from(root());
    let reads = audit.reads.clone();
    let modified = call_in_root(
        &remote,
        json!({"run_ids":ids,"cursor":pieces.join(".")}),
        audit,
    )
    .await
    .unwrap_err();
    assert_eq!(
        errors::diagnostic(&modified, false).category,
        Category::Validation
    );
    assert_eq!(reads.load(Ordering::Relaxed), 0);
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
async fn claude_initial_parent_and_model_totals_are_not_double_counted() {
    let (remote, _, _, target, _) = fixture().await;
    sqlx::query("UPDATE agent_runs SET provider_id='claude_code' WHERE id=?")
        .bind(target.agent_run_id)
        .execute(&remote.pool)
        .await
        .unwrap();
    let root = TempDir::new().unwrap();
    let result = json!({"type":"result","subtype":"success","is_error":false,"session_id":"native",
    "usage":{"input_tokens":4,"cache_creation_input_tokens":1,"cache_read_input_tokens":3,"output_tokens":2},
    "modelUsage":{
        "opus":{"inputTokens":4,"cacheCreationInputTokens":1,"cacheReadInputTokens":3,"outputTokens":2},
        "haiku":{"inputTokens":1,"cacheCreationInputTokens":0,"cacheReadInputTokens":0,"outputTokens":1}
    }});
    let messages = |fresh: bool| {
        [
            (
                NativeAuditChannel::NativeInput,
                json!({"intent":if fresh {"initial"} else {"follow_up"},"provider_session":null}),
            ),
            (
                NativeAuditChannel::Stdout,
                json!({"type":"system","subtype":"init","session_id":"native"}),
            ),
            (
                NativeAuditChannel::Stdout,
                json!({"type":"stream_event","parent_tool_use_id":"child","event":{"type":"message_delta","usage":{"output_tokens":1}}}),
            ),
            (NativeAuditChannel::Stdout, result.clone()),
            (NativeAuditChannel::Stdout, result.clone()),
        ]
    };
    write_attempt_with_evidence(
        &remote,
        &root,
        target.agent_run_id,
        1,
        0,
        messages(true),
        true,
    )
    .await;
    write_attempt(&remote, &root, target.agent_run_id, 2, 10, messages(false)).await;
    let answer = call_in_root(
        &remote,
        json!({"run_ids":[target.agent_run_id]}),
        root.path().to_path_buf(),
    )
    .await
    .unwrap();
    assert_eq!(
        answer["known_tokens"],
        json!({"input":9,"cached":3,"output":3})
    );
    assert_eq!(
        answer["parent_known_tokens"],
        json!({"input":8,"cached":3,"output":2})
    );
    assert_eq!(answer["known_tokens_by_model"]["haiku"]["output"], 1);
    assert_eq!(
        answer["missing"][0]["reason"],
        "claude_run_baseline_unverified"
    );

    let mut scan = ClaudeScan::default();
    for (index, (channel, mut message)) in messages(true).into_iter().enumerate() {
        if message["type"] == "result" {
            message.as_object_mut().unwrap().remove("modelUsage");
            message["usage"] = json!({"output_tokens":0});
        }
        let bytes = message.to_string();
        let frame = NativeAuditFrame::from_bytes(
            index as u64 + 1,
            at(0),
            NativeAuditDirection::Output,
            channel,
            "application/json",
            Uuid::nil(),
            bytes.as_bytes(),
        );
        let frame = if index == 1 { mark_fresh(frame) } else { frame };
        scan.observe(&frame, bytes.as_bytes());
    }
    let partial = scan.known().unwrap();
    assert!(partial.parent.input.is_none() && !partial.models_cover_parent());
    assert_eq!(partial.parent.output, Some(0));
}

#[tokio::test]
async fn claude_initial_label_cannot_admit_resumed_or_unattested_totals() {
    let (remote, _, _, target, _) = fixture().await;
    let root = TempDir::new().unwrap();
    let resumed = target.agent_run_id;
    let historical = create_run(&remote, None).await;
    for (run, flags) in [
        (resumed, json!(["--resume=older-session"])),
        (historical, Value::Null),
    ] {
        sqlx::query("UPDATE agent_runs SET provider_id='claude_code' WHERE id=?")
            .bind(run)
            .execute(&remote.pool)
            .await
            .unwrap();
        write_attempt(&remote, &root, run, 1, 0, [
            (NativeAuditChannel::NativeInput, json!({
                "intent":"initial","provider_session":null,
                "executor_config":{"additional_params":flags}
            })),
            (NativeAuditChannel::Stdout, json!({"type":"system","subtype":"init","session_id":"older-session"})),
            (NativeAuditChannel::Stdout, json!({
                "type":"result","subtype":"success","is_error":false,"session_id":"older-session",
                "modelUsage":{"opus":{"inputTokens":123000,"outputTokens":500,"cacheReadInputTokens":1000,"cacheCreationInputTokens":0}}
            })),
        ]).await;
    }
    let result = call_in_root(
        &remote,
        json!({"run_ids":[resumed,historical]}),
        root.path().to_path_buf(),
    )
    .await
    .unwrap();
    assert!(result["known_tokens"].is_null());
    assert_eq!(result["known_tokens_by_model"], json!({}));
    let missing = result["missing"].as_array().unwrap();
    assert_eq!(missing.len(), 2);
    assert!(
        missing
            .iter()
            .all(|row| row["reason"] == "claude_run_usage_unverified")
    );
}

#[tokio::test]
async fn cancellation_releases_admission_wait_without_opening_db_or_audit_files() {
    let (remote, _, _, target, _) = fixture().await;
    let temp = TempDir::new().unwrap();
    let root = AuditRoot::from(temp.path().to_path_buf());
    let slots = Semaphore::new(1);
    let occupied = slots.acquire().await.unwrap();
    let db = remote.pool.acquire().await.unwrap();
    let request_cancel = CancellationToken::new();
    let args = json!({"run_ids":[target.agent_run_id]});
    let mut scan = Box::pin(call_with_limit(
        &remote,
        args,
        root.clone(),
        &request_cancel,
        &slots,
        SCAN_TIMEOUT,
    ));
    assert!(futures_util::poll!(&mut scan).is_pending());
    request_cancel.cancel();
    let err = tokio::time::timeout(Duration::from_secs(1), scan)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(errors::message(&err), "Usage scan cancelled");
    assert_eq!(root.reads.load(Ordering::Relaxed), 0);
    drop(occupied);
    let request_cancel = CancellationToken::new();
    let mut scan = Box::pin(call_with_limit(
        &remote,
        json!({"run_ids":[target.agent_run_id]}),
        root.clone(),
        &request_cancel,
        &slots,
        SCAN_TIMEOUT,
    ));
    assert!(futures_util::poll!(&mut scan).is_pending());
    // The caller acquired the scan permit and is now waiting for the sole DB slot.
    assert_eq!(slots.available_permits(), 0);
    request_cancel.cancel();
    let err = tokio::time::timeout(Duration::from_secs(1), scan)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(errors::message(&err), "Usage scan cancelled");
    assert_eq!(root.reads.load(Ordering::Relaxed), 0);
    assert!(slots.try_acquire().is_ok());
    drop(db);
}

#[tokio::test]
async fn notification_releases_scan_and_db_while_an_audit_worker_is_blocked() {
    assert_active_scan_releases_resources(true).await;
}

#[tokio::test]
async fn deadline_releases_scan_and_db_even_without_a_notification() {
    assert_active_scan_releases_resources(false).await;
}

async fn assert_active_scan_releases_resources(notify: bool) {
    let temp = TempDir::new().unwrap();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(temp.path().join("test.sqlite"))
                .create_if_missing(true),
        )
        .await
        .unwrap();
    let (remote, _, _, target, _) = fixture_with_pool(pool).await;
    write_attempt(&remote, &temp, target.agent_run_id, 1, 0, codex_threads(1)).await;
    let slots = Arc::new(Semaphore::new(1));
    let request_cancel = CancellationToken::new();
    let (started, started_rx) = tokio::sync::oneshot::channel();
    let started = Mutex::new(Some(started));
    let (release, released) = std::sync::mpsc::channel();
    let released = Mutex::new(released);
    let mut root = AuditRoot::from(temp.path().to_path_buf());
    root.read_gate = Some(Arc::new(move || {
        if let Some(started) = started.lock().unwrap().take() {
            let _ = started.send(());
            let _ = released
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10));
        }
    }));
    let task = {
        let remote = remote.clone();
        let slots = slots.clone();
        let cancel = request_cancel.clone();
        tokio::spawn(async move {
            let limit = if notify {
                SCAN_TIMEOUT
            } else {
                Duration::from_secs(3)
            };
            call_with_limit(
                &remote,
                json!({"run_ids":[target.agent_run_id]}),
                root,
                &cancel,
                &slots,
                limit,
            )
            .await
        })
    };

    tokio::time::timeout(Duration::from_secs(2), started_rx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(slots.available_permits(), 0);
    assert_eq!(remote.pool.num_idle(), 0);
    if notify {
        request_cancel.cancel();
    }
    let result = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(
        errors::message(&result),
        if notify {
            "Usage scan cancelled"
        } else {
            "Usage scan deadline exceeded; select fewer Runs"
        }
    );
    assert_eq!(slots.available_permits(), 1);
    let mut reused = tokio::time::timeout(Duration::from_secs(2), remote.pool.acquire())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT 1")
            .fetch_one(&mut *reused)
            .await
            .unwrap(),
        1
    );
    release.send(()).unwrap();
}
