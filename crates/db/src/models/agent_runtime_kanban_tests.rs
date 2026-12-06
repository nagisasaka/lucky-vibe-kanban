async fn board_fixture(pool: &SqlitePool, workspace: Uuid) -> Uuid {
    let project = Uuid::new_v4();
    let issue = Uuid::new_v4();
    for (name, kind, hidden) in [
        ("TODO", Some("todo"), false),
        ("Ready", Some("ready"), false),
        ("In Progress", Some("in_progress"), false),
        ("In Review", Some("in_review"), false),
        ("Done", Some("done"), false),
        ("Cancelled", Some("cancelled"), true),
        ("Custom", None, false),
    ] {
        let (color, order) = match kind {
            Some("ready") => ("210 80% 52%", 100),
            None => ("x", 600),
            _ => ("blue", 0),
        };
        sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order,hidden,kind) VALUES(?,?,?,?,?,?,?)")
            .bind(Uuid::new_v4()).bind(project).bind(name).bind(color).bind(order).bind(hidden).bind(kind)
            .execute(pool).await.unwrap();
    }
    sqlx::query("INSERT INTO local_issues(id,project_id,status_id) SELECT ?,project_id,id FROM local_project_statuses WHERE project_id=? AND name='Ready'")
        .bind(issue).bind(project).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO local_workspace_links (workspace_id, issue_id) VALUES(?,?)")
        .bind(workspace)
        .bind(issue)
        .execute(pool)
        .await
        .unwrap();
    issue
}
async fn board_status(pool: &SqlitePool, issue: Uuid) -> String {
    sqlx::query_scalar("SELECT s.name FROM local_issues i JOIN local_project_statuses s ON s.id=i.status_id WHERE i.id=?")
        .bind(issue).fetch_one(pool).await.unwrap()
}
async fn board_rank(pool: &SqlitePool, issue: Uuid) -> f64 {
    sqlx::query_scalar("SELECT sort_order FROM local_issues WHERE id=?")
        .bind(issue)
        .fetch_one(pool)
        .await
        .unwrap()
}
async fn manual_status(pool: &SqlitePool, issue: Uuid, name: &str) {
    manual_status_at(pool, issue, name, Utc::now()).await;
}
async fn manual_status_at(pool: &SqlitePool, issue: Uuid, name: &str, at: DateTime<Utc>) {
    sqlx::query("UPDATE local_issues SET agent_status_owner=NULL, agent_status_return_id=NULL, agent_status_manual_changed_at=?, status_id=(SELECT id FROM local_project_statuses WHERE project_id=local_issues.project_id AND name=?) WHERE id=?")
        .bind(at).bind(name).bind(issue).execute(pool).await.unwrap();
}
async fn lifecycle(
    pool: &SqlitePool,
    request: &AgentRunRequestEnvelope,
    attempt: &RunAttemptRequest,
    seq: u64,
    status: AgentRunStatus,
    host: bool,
) {
    if status == AgentRunStatus::Running {
        // Mirror Host Started persistence before canonical projection. Preserve
        // explicit timestamps supplied by delayed/reordered-event fixtures.
        let recorded: Option<DateTime<Utc>> = sqlx::query_scalar(
            "SELECT process_started_at FROM agent_process_registry WHERE run_attempt_id=?",
        )
        .bind(attempt.run_attempt_id)
        .fetch_one(pool)
        .await
        .unwrap();
        if recorded.is_none() {
            record_start(pool, attempt, Utc::now()).await;
        }
    }
    let mut e = event(request, attempt, seq);
    e.payload = AgentEventPayload::LifecycleChanged { status };
    if host {
        AgentEventRecord::append_and_project_host_batch(
            pool,
            &[e],
            &[],
            &[],
            attempt.run_attempt_id,
            seq,
        )
        .await
        .unwrap();
    } else {
        AgentEventRecord::append_and_project(pool, &e)
            .await
            .unwrap();
    }
}
#[tokio::test]
async fn kanban_start_success_followup_and_replay_use_both_persistence_paths() {
    for host in [false, true] {
        let pool = setup_pool().await;
        let (session, workspace) = insert_anchors(&pool).await;
        let issue = board_fixture(&pool, workspace).await;
        assert_eq!(board_status(&pool, issue).await, "Ready");
        for turn in 0..2 {
            let (request, attempt) = requests(session, workspace, &format!("turn-{turn}"));
            AgentRunRecord::persist_identity_before_launch(&pool, &request, &attempt)
                .await
                .unwrap();
            lifecycle(&pool, &request, &attempt, 1, AgentRunStatus::Starting, host).await;
            assert_eq!(
                board_status(&pool, issue).await,
                if turn == 0 { "Ready" } else { "In Review" }
            );
            lifecycle(&pool, &request, &attempt, 2, AgentRunStatus::Running, host).await;
            assert_eq!(board_status(&pool, issue).await, "In Progress");
            assert_eq!(board_rank(&pool, issue).await, -(turn as f64 * 2.0 + 1.0));
            lifecycle(
                &pool,
                &request,
                &attempt,
                3,
                AgentRunStatus::Succeeded,
                host,
            )
            .await;
            assert_eq!(board_status(&pool, issue).await, "In Review");
            assert_eq!(board_rank(&pool, issue).await, -(turn as f64 * 2.0 + 2.0));
            manual_status(&pool, issue, "Ready").await;
            lifecycle(&pool, &request, &attempt, 4, AgentRunStatus::Running, host).await;
            lifecycle(
                &pool,
                &request,
                &attempt,
                5,
                AgentRunStatus::Succeeded,
                host,
            )
            .await;
            assert_eq!(board_status(&pool, issue).await, "Ready");
            manual_status(&pool, issue, "In Review").await;
        }
    }
}
#[tokio::test]
async fn kanban_implementation_terminal_outcomes_move_only_started_cards() {
    use executors::profile::ExecutionMode;

    for mode in [ExecutionMode::Code, ExecutionMode::Goal] {
        for terminal in [
            AgentRunStatus::Succeeded,
            AgentRunStatus::Failed,
            AgentRunStatus::Cancelled,
            AgentRunStatus::Crashed,
            AgentRunStatus::AuditFailed,
        ] {
            for started in [false, true] {
                let pool = setup_pool().await;
                let (session, workspace) = insert_anchors(&pool).await;
                let issue = board_fixture(&pool, workspace).await;
                let (request, mut attempt) = requests(session, workspace, "failure");
                attempt.executor_config.execution_mode = Some(mode);
                AgentRunRecord::persist_identity_before_launch(&pool, &request, &attempt)
                    .await
                    .unwrap();
                lifecycle(
                    &pool,
                    &request,
                    &attempt,
                    1,
                    if started {
                        AgentRunStatus::Running
                    } else {
                        AgentRunStatus::Starting
                    },
                    true,
                )
                .await;
                lifecycle(&pool, &request, &attempt, 2, terminal, true).await;
                assert_eq!(
                    board_status(&pool, issue).await,
                    if started { "In Review" } else { "Ready" }
                );
                assert_eq!(
                    AgentRunRecord::find(&pool, request.agent_run_id)
                        .await
                        .unwrap()
                        .unwrap()
                        .status,
                    terminal,
                );
            }
        }
    }
}
#[tokio::test]
async fn kanban_manual_changes_custom_columns_and_done_survive_completion() {
    for name in [
        "Ready",
        "In Progress",
        "Custom",
        "Done",
        "TODO",
        "Cancelled",
    ] {
        let pool = setup_pool().await;
        let (session, workspace) = insert_anchors(&pool).await;
        let issue = board_fixture(&pool, workspace).await;
        let (request, attempt) = requests(session, workspace, "manual");
        AgentRunRecord::persist_identity_before_launch(&pool, &request, &attempt)
            .await
            .unwrap();
        lifecycle(&pool, &request, &attempt, 1, AgentRunStatus::Running, false).await;
        manual_status(&pool, issue, name).await;
        lifecycle(&pool, &request, &attempt, 2, AgentRunStatus::Running, false).await;
        lifecycle(
            &pool,
            &request,
            &attempt,
            3,
            AgentRunStatus::Succeeded,
            false,
        )
        .await;
        assert_eq!(board_status(&pool, issue).await, name);
        if name == "Custom" {
            let (request, attempt) = requests(session, workspace, "protected-start");
            AgentRunRecord::persist_identity_before_launch(&pool, &request, &attempt)
                .await
                .unwrap();
            lifecycle(&pool, &request, &attempt, 1, AgentRunStatus::Running, false).await;
            assert_eq!(board_status(&pool, issue).await, name);
        }
    }
}
#[tokio::test]
async fn kanban_old_workspace_cannot_overwrite_newer_run() {
    let pool = setup_pool().await;
    let (session, workspace) = insert_anchors(&pool).await;
    let issue = board_fixture(&pool, workspace).await;
    let (old, old_attempt) = requests(session, workspace, "old");
    AgentRunRecord::persist_identity_before_launch(&pool, &old, &old_attempt)
        .await
        .unwrap();
    lifecycle(&pool, &old, &old_attempt, 1, AgentRunStatus::Running, true).await;
    let (session, workspace) = insert_anchors(&pool).await;
    sqlx::query("INSERT INTO local_workspace_links (workspace_id, issue_id) VALUES(?,?)")
        .bind(workspace)
        .bind(issue)
        .execute(&pool)
        .await
        .unwrap();
    let (new, new_attempt) = requests(session, workspace, "new");
    AgentRunRecord::persist_identity_before_launch(&pool, &new, &new_attempt)
        .await
        .unwrap();
    lifecycle(&pool, &new, &new_attempt, 1, AgentRunStatus::Running, true).await;
    lifecycle(
        &pool,
        &old,
        &old_attempt,
        2,
        AgentRunStatus::Succeeded,
        true,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "In Progress");
    lifecycle(
        &pool,
        &new,
        &new_attempt,
        2,
        AgentRunStatus::Succeeded,
        true,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "In Review");
}
#[tokio::test]
async fn kanban_status_migration_preserves_ids_links_and_custom_names() {
    let pool = setup_pool().await;
    let (_, workspace) = insert_anchors(&pool).await;
    let issue = board_fixture(&pool, workspace).await;
    let original: Uuid = sqlx::query_scalar("SELECT status_id FROM local_issues WHERE id=?")
        .bind(issue)
        .fetch_one(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE local_project_statuses SET name='Todo' WHERE id=?")
        .bind(original)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE local_project_statuses SET name='Todo' WHERE name='Custom'")
        .execute(&pool)
        .await
        .unwrap();
    let rename = include_str!("../../migrations/20261020190000_kanban_lifecycle.sql")
        .split("-- Ownership")
        .next()
        .unwrap();
    for _ in 0..2 {
        sqlx::raw_sql(rename).execute(&pool).await.unwrap();
    }
    assert_eq!(board_status(&pool, issue).await, "Not Started");
    let after: Uuid = sqlx::query_scalar("SELECT status_id FROM local_issues WHERE id=?")
        .bind(issue)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(original, after);
    let custom: String =
        sqlx::query_scalar("SELECT name FROM local_project_statuses WHERE color='x'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(custom, "Todo");
}

#[tokio::test]
async fn kanban_newest_success_waits_for_older_active_run_to_settle() {
    for older_terminal in [AgentRunStatus::Succeeded, AgentRunStatus::Failed] {
        let pool = setup_pool().await;
        let (session, workspace) = insert_anchors(&pool).await;
        let issue = board_fixture(&pool, workspace).await;
        let (old, old_attempt) = requests(session, workspace, "old");
        AgentRunRecord::persist_identity_before_launch(&pool, &old, &old_attempt)
            .await
            .unwrap();
        lifecycle(&pool, &old, &old_attempt, 1, AgentRunStatus::Running, true).await;
        let (session, workspace) = insert_anchors(&pool).await;
        sqlx::query("INSERT INTO local_workspace_links (workspace_id, issue_id) VALUES(?,?)")
            .bind(workspace)
            .bind(issue)
            .execute(&pool)
            .await
            .unwrap();
        let (new, new_attempt) = requests(session, workspace, "new");
        AgentRunRecord::persist_identity_before_launch(&pool, &new, &new_attempt)
            .await
            .unwrap();
        lifecycle(&pool, &new, &new_attempt, 1, AgentRunStatus::Running, true).await;
        lifecycle(
            &pool,
            &new,
            &new_attempt,
            2,
            AgentRunStatus::Succeeded,
            true,
        )
        .await;
        assert_eq!(board_status(&pool, issue).await, "In Progress");
        lifecycle(&pool, &old, &old_attempt, 2, older_terminal, true).await;
        assert_eq!(board_status(&pool, issue).await, "In Review");
    }
}
#[tokio::test]
async fn kanban_host_batch_and_board_effects_roll_back_together() {
    let pool = setup_pool().await;
    let (session, workspace) = insert_anchors(&pool).await;
    let issue = board_fixture(&pool, workspace).await;
    let (request, attempt) = requests(session, workspace, "atomic");
    AgentRunRecord::persist_identity_before_launch(&pool, &request, &attempt)
        .await
        .unwrap();
    record_start(&pool, &attempt, Utc::now()).await;
    let running = event(&request, &attempt, 1);
    let mut success = event(&request, &attempt, 2);
    success.payload = AgentEventPayload::LifecycleChanged {
        status: AgentRunStatus::Succeeded,
    };
    sqlx::raw_sql("CREATE TRIGGER fail_cursor BEFORE UPDATE OF last_host_event_sequence ON agent_process_registry BEGIN SELECT RAISE(ABORT,'fixture cursor failure'); END;").execute(&pool).await.unwrap();
    let events = [running, success];
    assert!(
        AgentEventRecord::append_and_project_host_batch(
            &pool,
            &events,
            &[],
            &[],
            attempt.run_attempt_id,
            2
        )
        .await
        .is_err()
    );
    assert_eq!(board_status(&pool, issue).await, "Ready");
    sqlx::query("DROP TRIGGER fail_cursor")
        .execute(&pool)
        .await
        .unwrap();
    AgentEventRecord::append_and_project_host_batch(
        &pool,
        &events,
        &[],
        &[],
        attempt.run_attempt_id,
        2,
    )
    .await
    .unwrap();
    assert_eq!(board_status(&pool, issue).await, "In Review");
    manual_status(&pool, issue, "Ready").await;
    AgentEventRecord::append_and_project_host_batch(
        &pool,
        &events,
        &[],
        &[],
        attempt.run_attempt_id,
        2,
    )
    .await
    .unwrap();
    assert_eq!(board_status(&pool, issue).await, "Ready");
}

#[tokio::test]
async fn kanban_delayed_start_and_old_success_cannot_hide_new_failure() {
    let pool = setup_pool().await;
    let (session, workspace) = insert_anchors(&pool).await;
    let issue = board_fixture(&pool, workspace).await;
    let (old, old_attempt) = requests(session, workspace, "old-delayed");
    AgentRunRecord::persist_identity_before_launch(&pool, &old, &old_attempt)
        .await
        .unwrap();
    let (new, new_attempt) = requests(session, workspace, "new-failed");
    AgentRunRecord::persist_identity_before_launch(&pool, &new, &new_attempt)
        .await
        .unwrap();
    record_start(
        &pool,
        &old_attempt,
        Utc::now() - chrono::Duration::seconds(10),
    )
    .await;
    lifecycle(&pool, &new, &new_attempt, 1, AgentRunStatus::Running, false).await;
    lifecycle(&pool, &new, &new_attempt, 2, AgentRunStatus::Failed, false).await;
    lifecycle(&pool, &old, &old_attempt, 1, AgentRunStatus::Running, false).await;
    let owner: Option<Uuid> =
        sqlx::query_scalar("SELECT agent_status_owner FROM local_issues WHERE id=?")
            .bind(issue)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(owner, Some(new_attempt.run_attempt_id));
    lifecycle(
        &pool,
        &old,
        &old_attempt,
        2,
        AgentRunStatus::Succeeded,
        false,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "In Review");
}

async fn record_start(pool: &SqlitePool, attempt: &RunAttemptRequest, at: DateTime<Utc>) {
    let pid: i64 = sqlx::query_scalar(
        "SELECT rowid + 1000 FROM agent_process_registry WHERE run_attempt_id=?",
    )
    .bind(attempt.run_attempt_id)
    .fetch_one(pool)
    .await
    .unwrap();
    AgentRunRecord::mark_process_started(
        pool,
        attempt.run_attempt_id,
        pid as u32,
        Some(pid as u32),
        Some("codex"),
        at,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn kanban_unstarted_newer_failure_does_not_block_older_actual_start() {
    let pool = setup_pool().await;
    let (session, workspace) = insert_anchors(&pool).await;
    let issue = board_fixture(&pool, workspace).await;
    let (a, aa) = requests(session, workspace, "reserved-a");
    AgentRunRecord::persist_identity_before_launch(&pool, &a, &aa)
        .await
        .unwrap();
    let (session, workspace) = insert_anchors(&pool).await;
    sqlx::query("INSERT INTO local_workspace_links (workspace_id, issue_id) VALUES(?,?)")
        .bind(workspace)
        .bind(issue)
        .execute(&pool)
        .await
        .unwrap();
    let (b, ba) = requests(session, workspace, "failed-before-start-b");
    AgentRunRecord::persist_identity_before_launch(&pool, &b, &ba)
        .await
        .unwrap();
    lifecycle(&pool, &b, &ba, 1, AgentRunStatus::Starting, true).await;
    lifecycle(&pool, &b, &ba, 2, AgentRunStatus::Failed, true).await;
    assert_eq!(board_status(&pool, issue).await, "Ready");
    lifecycle(&pool, &a, &aa, 1, AgentRunStatus::Running, true).await;
    assert_eq!(board_status(&pool, issue).await, "In Progress");
    lifecycle(&pool, &a, &aa, 2, AgentRunStatus::Succeeded, true).await;
    assert_eq!(board_status(&pool, issue).await, "In Review");
}

#[tokio::test]
async fn kanban_actual_start_order_ignores_admission_delivery_and_completion_order() {
    // A is admitted first but actually starts last. Test both delivery orders,
    // including timestamps within the same SQLite millisecond, and exact ties.
    for tied in [false, true] {
        for latest_delivered_first in [false, true] {
            for latest_finished_first in [false, true] {
                let pool = setup_pool().await;
                let (session, workspace) = insert_anchors(&pool).await;
                let issue = board_fixture(&pool, workspace).await;
                let (a, mut aa) = requests(session, workspace, "a");
                aa.executor_config.execution_mode = Some(executors::profile::ExecutionMode::Goal);
                aa.run_attempt_id = Uuid::from_u128(if tied { 2 } else { 1 });
                AgentRunRecord::persist_identity_before_launch(&pool, &a, &aa)
                    .await
                    .unwrap();
                let (session, workspace) = insert_anchors(&pool).await;
                sqlx::query("INSERT INTO local_workspace_links (workspace_id, issue_id) VALUES(?,?)")
                    .bind(workspace)
                    .bind(issue)
                    .execute(&pool)
                    .await
                    .unwrap();
                let (b, mut ba) = requests(session, workspace, "b");
                ba.run_attempt_id = Uuid::from_u128(if tied { 1 } else { 2 });
                AgentRunRecord::persist_identity_before_launch(&pool, &b, &ba)
                    .await
                    .unwrap();
                let base: DateTime<Utc> = "2026-10-20T12:00:00.123456700Z".parse().unwrap();
                record_start(
                    &pool,
                    &aa,
                    base + chrono::Duration::nanoseconds(if tied { 0 } else { 1 }),
                )
                .await;
                record_start(&pool, &ba, base).await;
                let starts = if latest_delivered_first {
                    [(&a, &aa), (&b, &ba)]
                } else {
                    [(&b, &ba), (&a, &aa)]
                };
                for (request, attempt) in starts {
                    lifecycle(&pool, request, attempt, 1, AgentRunStatus::Running, true).await;
                    assert_eq!(board_status(&pool, issue).await, "In Progress");
                    let owner: Option<Uuid> = sqlx::query_scalar(
                        "SELECT agent_status_owner FROM local_issues WHERE id=?",
                    )
                    .bind(issue)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                    assert_eq!(owner, Some(aa.run_attempt_id));
                }
                let finishes = if latest_finished_first {
                    [
                        (&a, &aa, AgentRunStatus::Succeeded),
                        (&b, &ba, AgentRunStatus::Failed),
                    ]
                } else {
                    [
                        (&b, &ba, AgentRunStatus::Succeeded),
                        (&a, &aa, AgentRunStatus::Succeeded),
                    ]
                };
                for (index, (request, attempt, status)) in finishes.into_iter().enumerate() {
                    lifecycle(&pool, request, attempt, 2, status, true).await;
                    assert_eq!(
                        board_status(&pool, issue).await,
                        if index == 0 {
                            "In Progress"
                        } else {
                            "In Review"
                        }
                    );
                }
                manual_status(&pool, issue, "Ready").await;
                lifecycle(&pool, &b, &ba, 3, AgentRunStatus::Succeeded, true).await;
                assert_eq!(board_status(&pool, issue).await, "Ready");
            }
        }
    }
}

#[tokio::test]
async fn kanban_missing_start_evidence_does_not_substitute_event_arrival_time() {
    let pool = setup_pool().await;
    let (session, workspace) = insert_anchors(&pool).await;
    let issue = board_fixture(&pool, workspace).await;
    let (request, attempt) = requests(session, workspace, "no-start-evidence");
    AgentRunRecord::persist_identity_before_launch(&pool, &request, &attempt)
        .await
        .unwrap();
    AgentEventRecord::append_and_project(&pool, &event(&request, &attempt, 1))
        .await
        .unwrap();
    lifecycle(
        &pool,
        &request,
        &attempt,
        2,
        AgentRunStatus::Succeeded,
        false,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "Ready");
}

#[tokio::test]
async fn kanban_done_followup_and_integration_receipts_use_shared_lifecycle() {
    use crate::models::integration::{IntegrationRun, tests::fixture};

    for host in [false, true] {
        let (pool, mut integration, done) = fixture().await;
        let issue = integration.payload.sources[0].selection.card_id;
        let workspace = integration.payload.sources[0].selection.workspace_id;
        let heads = [(workspace, integration.payload.sources[0].commit.clone())]
            .into_iter()
            .collect();
        let session = sqlx::query_scalar("SELECT id FROM sessions WHERE workspace_id=?")
            .bind(workspace)
            .fetch_one(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order,kind) VALUES(?,?,'In Review','blue',300,'in_review')")
            .bind(Uuid::new_v4()).bind(integration.project_id).execute(&pool).await.unwrap();
        // Model the previous Integration's settled workspace release.
        sqlx::query("DELETE FROM integration_reservations WHERE run_id=?")
            .bind(integration.id)
            .execute(&pool)
            .await
            .unwrap();
        let (old, old_attempt) = requests(session, workspace, "previous-implementation");
        AgentRunRecord::persist_identity_before_launch(&pool, &old, &old_attempt)
            .await
            .unwrap();
        lifecycle(&pool, &old, &old_attempt, 1, AgentRunStatus::Running, host).await;
        lifecycle(
            &pool,
            &old,
            &old_attempt,
            2,
            AgentRunStatus::Succeeded,
            host,
        )
        .await;
        integration.payload.published = true;
        integration.save(&pool).await.unwrap();
        IntegrationRun::complete_cards(&pool, integration.id, &heads)
            .await
            .unwrap();
        assert_eq!(board_status(&pool, issue).await, "Done");

        let (failed, failed_attempt) = requests(session, workspace, "prestart-failure");
        AgentRunRecord::persist_identity_before_launch(&pool, &failed, &failed_attempt)
            .await
            .unwrap();
        lifecycle(
            &pool,
            &failed,
            &failed_attempt,
            1,
            AgentRunStatus::Failed,
            host,
        )
        .await;
        assert_eq!(board_status(&pool, issue).await, "Done");

        let (request, attempt) = requests(session, workspace, "done-followup");
        AgentRunRecord::persist_identity_before_launch(&pool, &request, &attempt)
            .await
            .unwrap();
        lifecycle(&pool, &request, &attempt, 1, AgentRunStatus::Starting, host).await;
        assert_eq!(board_status(&pool, issue).await, "Done");
        lifecycle(&pool, &request, &attempt, 2, AgentRunStatus::Running, host).await;
        assert_eq!(board_status(&pool, issue).await, "In Progress");
        lifecycle(&pool, &old, &old_attempt, 3, AgentRunStatus::Running, host).await;
        lifecycle(
            &pool,
            &old,
            &old_attempt,
            4,
            AgentRunStatus::Succeeded,
            host,
        )
        .await;
        assert_eq!(board_status(&pool, issue).await, "In Progress");
        // A past publication's repeated completion must not undo the new run.
        IntegrationRun::complete_cards(&pool, integration.id, &heads)
            .await
            .unwrap();
        assert_eq!(board_status(&pool, issue).await, "In Progress");
        lifecycle(
            &pool,
            &request,
            &attempt,
            3,
            AgentRunStatus::Succeeded,
            host,
        )
        .await;
        assert_eq!(board_status(&pool, issue).await, "In Review");
        IntegrationRun::complete_cards(&pool, integration.id, &heads)
            .await
            .unwrap();
        assert_eq!(board_status(&pool, issue).await, "In Review");

        // A new confirmed publication has its own receipt and completes the card.
        let next_id = Uuid::new_v4();
        integration.payload.sources[0].done_result = None;
        sqlx::query("INSERT INTO integration_runs(id,request_key,project_id,repository_id,storage_identity,target_ref,status,payload) VALUES(?,?,?,?, '/git/common','refs/heads/test','queued',?)")
            .bind(next_id).bind(next_id.to_string()).bind(integration.project_id)
            .bind(integration.repository_id).bind(&integration.payload).execute(&pool).await.unwrap();
        let completed = IntegrationRun::complete_cards(&pool, next_id, &heads)
            .await
            .unwrap();
        assert_eq!(
            completed.payload.sources[0].done_result.as_deref(),
            Some("done")
        );
        assert_eq!(board_status(&pool, issue).await, "Done");
        // Even fresh event IDs from the old terminal attempt cannot reopen Done.
        lifecycle(&pool, &request, &attempt, 4, AgentRunStatus::Running, host).await;
        lifecycle(
            &pool,
            &request,
            &attempt,
            5,
            AgentRunStatus::Succeeded,
            host,
        )
        .await;
        assert_eq!(board_status(&pool, issue).await, "Done");
        let status: Uuid = sqlx::query_scalar("SELECT status_id FROM local_issues WHERE id=?")
            .bind(issue)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(status, done);
    }
}

#[tokio::test]
async fn issue_archive_does_not_freeze_automatic_status_transitions_or_clear_archive() {
    for host in [false, true] {
        let pool = setup_pool().await;
        sqlx::query("ALTER TABLE local_issues ADD COLUMN archived INTEGER NOT NULL DEFAULT 0")
            .execute(&pool)
            .await
            .unwrap();
        let (session, workspace) = insert_anchors(&pool).await;
        let issue = board_fixture(&pool, workspace).await;
        sqlx::query("UPDATE local_issues SET archived=1 WHERE id=?")
            .bind(issue)
            .execute(&pool)
            .await
            .unwrap();
        let (request, attempt) = requests(session, workspace, "archived-followup");
        AgentRunRecord::persist_identity_before_launch(&pool, &request, &attempt)
            .await
            .unwrap();
        lifecycle(&pool, &request, &attempt, 1, AgentRunStatus::Running, host).await;
        assert_eq!(board_status(&pool, issue).await, "In Progress");
        lifecycle(
            &pool,
            &request,
            &attempt,
            2,
            AgentRunStatus::Succeeded,
            host,
        )
        .await;
        assert_eq!(board_status(&pool, issue).await, "In Review");
        assert!(
            sqlx::query_scalar::<_, bool>("SELECT archived FROM local_issues WHERE id=?")
                .bind(issue)
                .fetch_one(&pool)
                .await
                .unwrap()
        );
    }
}

#[tokio::test]
async fn kanban_activity_terminal_promotes_once_on_both_paths() {
    for host in [false, true] {
        for status in [
            AgentRunStatus::Succeeded,
            AgentRunStatus::Failed,
            AgentRunStatus::Cancelled,
            AgentRunStatus::Crashed,
            AgentRunStatus::AuditFailed,
        ] {
            let pool = setup_pool().await;
            let (session, workspace) = insert_anchors(&pool).await;
            let issue = board_fixture(&pool, workspace).await;
            let (request, attempt) = requests(session, workspace, "activity");
            AgentRunRecord::persist_identity_before_launch(&pool, &request, &attempt)
                .await
                .unwrap();
            lifecycle(&pool, &request, &attempt, 1, AgentRunStatus::Running, host).await;
            let before: f64 = sqlx::query_scalar("SELECT sort_order FROM local_issues WHERE id=?")
                .bind(issue)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(before, -1.0, "running promotes once");
            let mut log = event(&request, &attempt, 2);
            log.payload = AgentEventPayload::Message {
                message: CanonicalMessage {
                    message_id: Uuid::new_v4(),
                    role: AgentRuntimeMessageRole::Assistant,
                    content: "stream chunk".into(),
                },
                final_output: false,
            };
            if host {
                AgentEventRecord::append_and_project_host_batch(
                    &pool,
                    &[log],
                    &[],
                    &[],
                    attempt.run_attempt_id,
                    2,
                )
                .await
                .unwrap();
            } else {
                AgentEventRecord::append_and_project(&pool, &log)
                    .await
                    .unwrap();
            }
            let unchanged: f64 =
                sqlx::query_scalar("SELECT sort_order FROM local_issues WHERE id=?")
                    .bind(issue)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(unchanged, before, "streaming is not an activity promotion");
            lifecycle(&pool, &request, &attempt, 3, status, host).await;
            let rank: f64 = sqlx::query_scalar("SELECT sort_order FROM local_issues WHERE id=?")
                .bind(issue)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(rank, before - 1.0);
            // A later terminal event for the same run cannot undo a manual order.
            sqlx::query("UPDATE local_issues SET sort_order=42 WHERE id=?")
                .bind(issue)
                .execute(&pool)
                .await
                .unwrap();
            lifecycle(&pool, &request, &attempt, 4, status, host).await;
            let rank: f64 = sqlx::query_scalar("SELECT sort_order FROM local_issues WHERE id=?")
                .bind(issue)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(rank, 42.0);
        }
    }
}

#[tokio::test]
async fn kanban_activity_promotes_on_start_and_wait_entry_in_all_modes() {
    use executors::profile::ExecutionMode;

    for host in [false, true] {
        for (mode, running_column, completed_column) in [
            (ExecutionMode::Code, "In Progress", "In Review"),
            (ExecutionMode::Goal, "In Progress", "In Review"),
            (ExecutionMode::Plan, "In Progress", "Ready"),
            (ExecutionMode::Review, "In Progress", "Ready"),
            (ExecutionMode::Review, "In Progress", "TODO"),
        ] {
            let pool = setup_pool().await;
            let (session, workspace) = insert_anchors(&pool).await;
            let issue = board_fixture(&pool, workspace).await;
            if completed_column == "TODO" {
                manual_status(&pool, issue, "TODO").await;
            }
            let (request, mut attempt) = requests(session, workspace, "activity-wait");
            attempt.executor_config.execution_mode = Some(mode);
            AgentRunRecord::persist_identity_before_launch(&pool, &request, &attempt)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO local_issues(id,project_id,status_id,sort_order)
                 SELECT ?,s.project_id,s.id,-100 FROM local_project_statuses s
                 JOIN local_issues i ON i.project_id=s.project_id
                 WHERE i.id=? AND s.name=?",
            )
            .bind(Uuid::new_v4())
            .bind(issue)
            .bind(running_column)
            .execute(&pool)
            .await
            .unwrap();

            lifecycle(&pool, &request, &attempt, 1, AgentRunStatus::Running, host).await;
            assert_eq!(board_status(&pool, issue).await, running_column);
            assert_eq!(board_rank(&pool, issue).await, -101.0);

            for (seq, status, expected_rank) in [
                (2, AgentRunStatus::AwaitingInput, -102.0),
                (3, AgentRunStatus::AwaitingInput, -102.0),
                (4, AgentRunStatus::Running, -102.0),
                (5, AgentRunStatus::AwaitingApproval, -103.0),
            ] {
                lifecycle(&pool, &request, &attempt, seq, status, host).await;
                assert_eq!(board_rank(&pool, issue).await, expected_rank);
                assert_eq!(board_status(&pool, issue).await, running_column);
            }
            sqlx::query("UPDATE local_issues SET sort_order=42 WHERE id=?")
                .bind(issue)
                .execute(&pool)
                .await
                .unwrap();
            for (seq, status) in [
                (6, AgentRunStatus::AwaitingApproval),
                (7, AgentRunStatus::Running),
                (8, AgentRunStatus::Cancelling),
            ] {
                lifecycle(&pool, &request, &attempt, seq, status, host).await;
                assert_eq!(board_rank(&pool, issue).await, 42.0);
                assert_eq!(board_status(&pool, issue).await, running_column);
            }
            lifecycle(
                &pool,
                &request,
                &attempt,
                9,
                AgentRunStatus::Succeeded,
                host,
            )
            .await;
            assert_eq!(board_status(&pool, issue).await, completed_column);
            assert_eq!(
                board_rank(&pool, issue).await,
                if completed_column == running_column {
                    -101.0
                } else {
                    41.0
                }
            );
        }
    }
}

#[tokio::test]
async fn kanban_activity_terminal_stops_under_explicit_sort() {
    for host in [false, true] {
        let pool = setup_pool().await;
        let (session, workspace) = insert_anchors(&pool).await;
        let issue = board_fixture(&pool, workspace).await;
        let project: Uuid = sqlx::query_scalar("SELECT project_id FROM local_issues WHERE id=?")
            .bind(issue)
            .fetch_one(&pool)
            .await
            .unwrap();
        let preferences = serde_json::json!({"data":{"kanban_project_view_preferences":{project.to_string():{"team":{"filters":{"sortField":"title"}}}}}});
        sqlx::query("INSERT INTO scratch(id,scratch_type,payload) VALUES(?,'UI_PREFERENCES',?)")
            .bind(Uuid::from_u128(1))
            .bind(preferences.to_string())
            .execute(&pool)
            .await
            .unwrap();
        let (request, attempt) = requests(session, workspace, "sorted-activity");
        AgentRunRecord::persist_identity_before_launch(&pool, &request, &attempt)
            .await
            .unwrap();
        lifecycle(&pool, &request, &attempt, 1, AgentRunStatus::Running, host).await;
        lifecycle(
            &pool,
            &request,
            &attempt,
            2,
            AgentRunStatus::Succeeded,
            host,
        )
        .await;
        let rank: f64 = sqlx::query_scalar("SELECT sort_order FROM local_issues WHERE id=?")
            .bind(issue)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rank, 0.0);
        assert_eq!(board_status(&pool, issue).await, "In Review");
    }
}

#[tokio::test]
async fn kanban_generated_issue_uses_product_publication_on_both_event_paths() {
    for host in [false, true] {
        let (pool, integration, _) = super::super::integration::tests::fixture().await;
        let issue = integration.payload.sources[0].selection.card_id;
        let workspace = integration.payload.sources[0].selection.workspace_id;
        let session = sqlx::query_scalar("SELECT id FROM sessions WHERE workspace_id=?")
            .bind(workspace)
            .fetch_one(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM integration_reservations")
            .execute(&pool)
            .await
            .unwrap();
        let (request, attempt) = requests(session, workspace, "generated-writer");
        sqlx::query("UPDATE workspaces SET execution_owner=? WHERE id=?")
            .bind(serde_json::json!({"kind":"openwiki_sync","run_id":request.agent_run_id,"repository_id":integration.repository_id}).to_string())
            .bind(workspace).execute(&pool).await.unwrap();
        AgentRunRecord::persist_identity_before_launch(&pool, &request, &attempt)
            .await
            .unwrap();
        sqlx::query("INSERT INTO generated_issue_workspaces(workspace_id,issue_id,project_id,owner_kind,repository_id,owner_run_id) VALUES(?,?,?,'openwiki_sync',?,?)")
            .bind(workspace).bind(issue).bind(integration.project_id).bind(integration.repository_id)
            .bind(request.agent_run_id.to_string()).execute(&pool).await.unwrap();
        lifecycle(&pool, &request, &attempt, 1, AgentRunStatus::Running, host).await;
        lifecycle(
            &pool,
            &request,
            &attempt,
            2,
            AgentRunStatus::Succeeded,
            host,
        )
        .await;
        assert_eq!(board_status(&pool, issue).await, "In Progress");
        sqlx::query("UPDATE workspaces SET execution_owner=json_set(execution_owner,'$.result',json('{\"status\":\"succeeded\"}')) WHERE id=?")
            .bind(workspace).execute(&pool).await.unwrap();
        assert_eq!(board_status(&pool, issue).await, "Done");
        // A later unrelated Agent in the same linked Workspace cannot reopen
        // the dedicated product Issue via the generic Agent lifecycle.
        let (new, new_attempt) = requests(session, workspace, "unrelated");
        AgentRunRecord::persist_identity_before_launch(&pool, &new, &new_attempt)
            .await
            .unwrap();
        lifecycle(&pool, &new, &new_attempt, 1, AgentRunStatus::Running, host).await;
        lifecycle(
            &pool,
            &new,
            &new_attempt,
            2,
            AgentRunStatus::Succeeded,
            host,
        )
        .await;
        assert_eq!(board_status(&pool, issue).await, "Done");
    }
}

#[tokio::test]
async fn kanban_studies_return_to_the_original_column() {
    use executors::profile::ExecutionMode;

    for mode in [ExecutionMode::Review, ExecutionMode::Plan] {
        for column in [
            "TODO",
            "Ready",
            "In Progress",
            "In Review",
            "Done",
            "Cancelled",
            "Custom",
        ] {
            if mode == ExecutionMode::Plan && column == "TODO" {
                continue; // Admission is covered by the TODO test.
            }
            let pool = setup_pool().await;
            let (session, workspace) = insert_anchors(&pool).await;
            let issue = board_fixture(&pool, workspace).await;
            manual_status(&pool, issue, column).await;
            for (index, terminal) in [
                AgentRunStatus::Succeeded,
                AgentRunStatus::Failed,
                AgentRunStatus::Cancelled,
                AgentRunStatus::Crashed,
                AgentRunStatus::AuditFailed,
            ]
            .into_iter()
            .enumerate()
            {
                let (request, mut attempt) =
                    requests(session, workspace, &format!("{mode:?}-{index}"));
                attempt.executor_config.execution_mode = Some(mode);
                AgentRunRecord::persist_identity_before_launch(&pool, &request, &attempt)
                    .await
                    .unwrap();
                lifecycle(&pool, &request, &attempt, 1, AgentRunStatus::Running, false).await;
                let running_column = match column {
                    "TODO" | "Ready" | "In Review" | "Done" => "In Progress",
                    _ => column,
                };
                assert_eq!(board_status(&pool, issue).await, running_column);
                lifecycle(
                    &pool,
                    &request,
                    &attempt,
                    2,
                    AgentRunStatus::AwaitingInput,
                    false,
                )
                .await;
                assert_eq!(board_status(&pool, issue).await, running_column);
                lifecycle(&pool, &request, &attempt, 3, terminal, false).await;
                assert_eq!(board_status(&pool, issue).await, column);
                let run = AgentRunRecord::find(&pool, request.agent_run_id)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(run.status, terminal);
            }
        }
    }
}

#[tokio::test]
async fn kanban_study_advances_issue_revision_on_start_and_restore() {
    use executors::profile::ExecutionMode;

    let pool = setup_pool().await;
    let (session, workspace) = insert_anchors(&pool).await;
    let issue = board_fixture(&pool, workspace).await;
    // Project transfer accepts leap seconds, which SQLite cannot parse directly.
    sqlx::query("UPDATE local_issues SET updated_at = '2099-12-31T23:59:60Z' WHERE id = ?")
        .bind(issue)
        .execute(&pool)
        .await
        .unwrap();

    let (request, mut attempt) = requests(session, workspace, "study-revision");
    attempt.executor_config.execution_mode = Some(ExecutionMode::Plan);
    AgentRunRecord::persist_identity_before_launch(&pool, &request, &attempt)
        .await
        .unwrap();

    lifecycle(&pool, &request, &attempt, 1, AgentRunStatus::Running, false).await;
    assert_eq!(board_status(&pool, issue).await, "In Progress");
    let started_revision: String =
        sqlx::query_scalar("SELECT updated_at FROM local_issues WHERE id = ?")
            .bind(issue)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(started_revision, "2100-01-01 00:00:00.001");

    lifecycle(
        &pool,
        &request,
        &attempt,
        2,
        AgentRunStatus::Succeeded,
        false,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "Ready");
    let restored_revision: String =
        sqlx::query_scalar("SELECT updated_at FROM local_issues WHERE id = ?")
            .bind(issue)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(restored_revision, "2100-01-01 00:00:00.002");
}

async fn linked_run(
    pool: &SqlitePool,
    issue: Uuid,
    key: &str,
    mode: executors::profile::ExecutionMode,
) -> (AgentRunRequestEnvelope, RunAttemptRequest) {
    let (session, workspace) = insert_anchors(pool).await;
    sqlx::query("INSERT INTO local_workspace_links (workspace_id, issue_id) VALUES(?,?)")
        .bind(workspace)
        .bind(issue)
        .execute(pool)
        .await
        .unwrap();
    let (request, mut attempt) = requests(session, workspace, key);
    attempt.executor_config.execution_mode = Some(mode);
    AgentRunRecord::persist_identity_before_launch(pool, &request, &attempt)
        .await
        .unwrap();
    (request, attempt)
}

#[tokio::test]
async fn kanban_parallel_modes_keep_owner_until_the_last_run() {
    use executors::profile::ExecutionMode::{Code, Goal, Plan, Review};

    for (other_mode, destination) in [(Review, "Done"), (Code, "In Review"), (Goal, "In Review")] {
        for reverse_start in [false, true] {
            for reverse_finish in [false, true] {
                let pool = setup_pool().await;
                let (_, workspace) = insert_anchors(&pool).await;
                let issue = board_fixture(&pool, workspace).await;
                manual_status(&pool, issue, "Done").await;
                let first = linked_run(&pool, issue, "study", Plan).await;
                let second = linked_run(&pool, issue, "peer", other_mode).await;
                sqlx::query(
                    "UPDATE local_project_statuses SET hidden=1 WHERE kind IN ('in_progress','in_review')",
                )
                .execute(&pool)
                .await
                .unwrap();
                let mut runs = [&first, &second];
                if reverse_start {
                    runs.reverse();
                }
                for (request, attempt) in runs {
                    lifecycle(&pool, request, attempt, 1, AgentRunStatus::Running, true).await;
                    assert_eq!(board_status(&pool, issue).await, "In Progress");
                }
                if reverse_finish != reverse_start {
                    runs.reverse();
                }
                for (index, (request, attempt)) in runs.into_iter().enumerate() {
                    lifecycle(&pool, request, attempt, 2, AgentRunStatus::Failed, true).await;
                    assert_eq!(
                        board_status(&pool, issue).await,
                        if index == 0 {
                            "In Progress"
                        } else {
                            destination
                        }
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn kanban_unstarted_peer_can_release_a_finished_owner() {
    use executors::profile::ExecutionMode::{Code, Plan, Review};

    for (mode, destination) in [(Code, "In Review"), (Plan, "Ready"), (Review, "TODO")] {
        let pool = setup_pool().await;
        let (_, workspace) = insert_anchors(&pool).await;
        let issue = board_fixture(&pool, workspace).await;
        if destination == "TODO" {
            manual_status(&pool, issue, "TODO").await;
        }
        let (owner, owner_attempt) = linked_run(&pool, issue, "owner", mode).await;
        let (pending, pending_attempt) = linked_run(&pool, issue, "pending", Review).await;
        lifecycle(
            &pool,
            &owner,
            &owner_attempt,
            1,
            AgentRunStatus::Running,
            false,
        )
        .await;
        lifecycle(
            &pool,
            &owner,
            &owner_attempt,
            2,
            AgentRunStatus::Failed,
            false,
        )
        .await;
        assert_eq!(board_status(&pool, issue).await, "In Progress");
        lifecycle(
            &pool,
            &pending,
            &pending_attempt,
            1,
            AgentRunStatus::Cancelled,
            true,
        )
        .await;
        assert_eq!(board_status(&pool, issue).await, destination);
    }
}

#[tokio::test]
async fn kanban_manual_edit_compares_host_evidence_at_full_precision_after_reopen() {
    use executors::profile::ExecutionMode::{Code, Plan, Review};

    for column in ["TODO", "Ready", "In Progress"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kanban.sqlite");
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await
            .unwrap();
        setup_schema(&pool).await;
        let (_, workspace) = insert_anchors(&pool).await;
        let issue = board_fixture(&pool, workspace).await;
        let (previous, previous_attempt) = linked_run(&pool, issue, "previous-study", Plan).await;
        let (old, old_attempt) = linked_run(&pool, issue, "old-code", Code).await;
        let (equal, equal_attempt) = linked_run(&pool, issue, "equal-code", Code).await;
        let (fresh, fresh_attempt) = linked_run(&pool, issue, "new-review", Review).await;
        lifecycle(
            &pool,
            &previous,
            &previous_attempt,
            1,
            AgentRunStatus::Running,
            true,
        )
        .await;
        let edit: DateTime<Utc> = "2099-12-02T12:34:56.123456700Z".parse().unwrap();
        manual_status_at(&pool, issue, column, edit).await;
        let ownership: (Option<Uuid>, Option<Uuid>) = sqlx::query_as(
            "SELECT agent_status_owner, agent_status_return_id FROM local_issues WHERE id=?",
        )
        .bind(issue)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(ownership, (None, None));
        pool.close().await;

        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await
            .unwrap();
        for (request, attempt, offset) in [(&old, &old_attempt, -1), (&equal, &equal_attempt, 0)] {
            record_start(&pool, attempt, edit + chrono::Duration::nanoseconds(offset)).await;
            let started = event(request, attempt, 1);
            assert_eq!(
                AgentEventRecord::append_and_project(&pool, &started)
                    .await
                    .unwrap(),
                ReducerApply::Applied
            );
            assert_eq!(
                AgentEventRecord::append_and_project(&pool, &started)
                    .await
                    .unwrap(),
                ReducerApply::Duplicate
            );
            assert_eq!(board_status(&pool, issue).await, column);
            let owner: Option<Uuid> =
                sqlx::query_scalar("SELECT agent_status_owner FROM local_issues WHERE id=?")
                    .bind(issue)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(owner, None);
        }
        record_start(
            &pool,
            &fresh_attempt,
            edit + chrono::Duration::nanoseconds(1),
        )
        .await;
        lifecycle(
            &pool,
            &fresh,
            &fresh_attempt,
            1,
            AgentRunStatus::Running,
            true,
        )
        .await;
        assert_eq!(board_status(&pool, issue).await, "In Progress");
        pool.close().await;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        lifecycle(
            &pool,
            &fresh,
            &fresh_attempt,
            2,
            AgentRunStatus::Failed,
            true,
        )
        .await;
        assert_eq!(board_status(&pool, issue).await, column);
        lifecycle(
            &pool,
            &previous,
            &previous_attempt,
            2,
            AgentRunStatus::Succeeded,
            true,
        )
        .await;
        assert_eq!(board_status(&pool, issue).await, column);
    }
}

#[tokio::test]
async fn kanban_late_start_evidence_resolves_the_correct_pending_peer() {
    use executors::profile::ExecutionMode::{Code, Review};

    let pool = setup_pool().await;
    let (_, workspace) = insert_anchors(&pool).await;
    let issue = board_fixture(&pool, workspace).await;
    let (old, old_attempt) = linked_run(&pool, issue, "old-code", Code).await;
    let (review, review_attempt) = linked_run(&pool, issue, "new-review", Review).await;
    let edit = Utc::now();
    manual_status_at(&pool, issue, "Ready", edit).await;
    lifecycle(
        &pool,
        &review,
        &review_attempt,
        1,
        AgentRunStatus::Running,
        true,
    )
    .await;
    lifecycle(
        &pool,
        &review,
        &review_attempt,
        2,
        AgentRunStatus::Succeeded,
        true,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "In Progress");
    record_start(&pool, &old_attempt, edit - chrono::Duration::nanoseconds(1)).await;
    lifecycle(&pool, &old, &old_attempt, 1, AgentRunStatus::Running, true).await;
    assert_eq!(board_status(&pool, issue).await, "Ready");
}

#[tokio::test]
async fn kanban_terminal_before_running_can_use_durable_start_evidence() {
    use executors::profile::ExecutionMode::Goal;

    let pool = setup_pool().await;
    let (_, workspace) = insert_anchors(&pool).await;
    let issue = board_fixture(&pool, workspace).await;
    let (run, attempt) = linked_run(&pool, issue, "start-observed-with-failure", Goal).await;
    lifecycle(&pool, &run, &attempt, 1, AgentRunStatus::Starting, true).await;
    record_start(&pool, &attempt, Utc::now()).await;
    lifecycle(&pool, &run, &attempt, 2, AgentRunStatus::AuditFailed, false).await;
    assert_eq!(board_status(&pool, issue).await, "In Review");
}

#[tokio::test]
async fn kanban_host_started_delivered_during_cancellation_acquires_owner() {
    use executors::profile::ExecutionMode::Code;

    let pool = setup_pool().await;
    let (_, workspace) = insert_anchors(&pool).await;
    let issue = board_fixture(&pool, workspace).await;
    let (run, attempt) = linked_run(&pool, issue, "late-start-during-cancellation", Code).await;
    lifecycle(&pool, &run, &attempt, 1, AgentRunStatus::Starting, true).await;
    lifecycle(&pool, &run, &attempt, 2, AgentRunStatus::Cancelling, false).await;
    assert_eq!(board_status(&pool, issue).await, "Ready");
    let started_at = Utc::now();
    record_start(&pool, &attempt, started_at).await;
    let mut started = event(&run, &attempt, 3);
    started.timestamp = started_at;
    AgentEventRecord::append_and_project_host_batch(
        &pool,
        &[started],
        &[],
        &[],
        attempt.run_attempt_id,
        3,
    )
    .await
    .unwrap();
    assert_eq!(board_status(&pool, issue).await, "In Progress");
    lifecycle(&pool, &run, &attempt, 4, AgentRunStatus::Cancelled, true).await;
    assert_eq!(board_status(&pool, issue).await, "In Review");
}

#[tokio::test]
async fn kanban_degraded_terminal_can_settle_an_existing_owner() {
    use executors::profile::ExecutionMode::{Code, Plan};

    for (mode, destination) in [(Code, "In Review"), (Plan, "Ready")] {
        let pool = setup_pool().await;
        let (_, workspace) = insert_anchors(&pool).await;
        let issue = board_fixture(&pool, workspace).await;
        let (run, attempt) = linked_run(&pool, issue, "degraded-owner", mode).await;
        lifecycle(&pool, &run, &attempt, 1, AgentRunStatus::Running, false).await;
        assert_eq!(board_status(&pool, issue).await, "In Progress");

        let mut terminal = event(&run, &attempt, 3); // The gap degrades the projection.
        terminal.payload = AgentEventPayload::LifecycleChanged {
            status: AgentRunStatus::AuditFailed,
        };
        assert_eq!(
            AgentEventRecord::append_and_project(&pool, &terminal)
                .await
                .unwrap(),
            ReducerApply::AppliedDegraded
        );
        assert_eq!(board_status(&pool, issue).await, destination);
        assert_eq!(board_rank(&pool, issue).await, -2.0);
        let run = AgentRunRecord::find(&pool, run.agent_run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.status, AgentRunStatus::AuditFailed);
        assert_eq!(run.projection_status, ProjectionStatus::ProjectionDegraded);
    }
}

#[tokio::test]
async fn kanban_quarantined_started_can_settle_audit_failure_from_durable_evidence() {
    use executors::profile::ExecutionMode::{Code, Review};

    for (with_study, manually_changed, started) in [
        (false, false, true),
        (true, false, true),
        (true, false, false),
        (false, true, true),
        (true, true, true),
    ] {
        let pool = setup_pool().await;
        let (_, workspace) = insert_anchors(&pool).await;
        let issue = board_fixture(&pool, workspace).await;
        let (code, attempt) = linked_run(&pool, issue, "quarantined-code", Code).await;
        lifecycle(&pool, &code, &attempt, 1, AgentRunStatus::Starting, false).await;
        if started {
            record_start(&pool, &attempt, Utc::now()).await;
        }
        AgentRunRecord::record_projection_failure_and_advance_cursor(
            &pool,
            code.agent_run_id,
            attempt.run_attempt_id,
            1,
            "fixture",
            "isolated Started projection",
        )
        .await
        .unwrap();
        let study = if with_study {
            let (study, attempt) = linked_run(&pool, issue, "parallel-review", Review).await;
            lifecycle(&pool, &study, &attempt, 1, AgentRunStatus::Running, true).await;
            Some((study, attempt))
        } else {
            None
        };
        if manually_changed {
            manual_status(&pool, issue, "Ready").await;
        }
        lifecycle(&pool, &code, &attempt, 2, AgentRunStatus::AuditFailed, true).await;
        let run = AgentRunRecord::find(&pool, code.agent_run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.status, AgentRunStatus::AuditFailed);
        assert_eq!(run.projection_status, ProjectionStatus::ProjectionDegraded);
        let destination = if started && !manually_changed {
            "In Review"
        } else {
            "Ready"
        };
        if let Some((study, attempt)) = study {
            assert_eq!(
                board_status(&pool, issue).await,
                if manually_changed {
                    "Ready"
                } else {
                    "In Progress"
                }
            );
            lifecycle(&pool, &study, &attempt, 2, AgentRunStatus::Succeeded, true).await;
        }
        assert_eq!(board_status(&pool, issue).await, destination);
    }
}

#[tokio::test]
async fn kanban_quarantined_started_survives_waits_and_audit_failure() {
    use executors::profile::ExecutionMode::{Code, Goal, Plan};

    for (wait, with_plan, plan_finishes_first, edit_during_wait, deliver_evidence_late) in [
        (AgentRunStatus::AwaitingInput, false, false, false, false),
        (AgentRunStatus::AwaitingInput, false, false, true, false),
        (AgentRunStatus::AwaitingInput, false, false, false, true),
        (AgentRunStatus::AwaitingApproval, true, false, false, false),
        (AgentRunStatus::AwaitingApproval, true, true, false, false),
    ] {
        let pool = setup_pool().await;
        let (_, workspace) = insert_anchors(&pool).await;
        let issue = board_fixture(&pool, workspace).await;
        let mode = if with_plan { Goal } else { Code };
        let (run, attempt) = linked_run(&pool, issue, "quarantined-before-wait", mode).await;
        lifecycle(&pool, &run, &attempt, 1, AgentRunStatus::Starting, false).await;
        let started_at = Utc::now();
        if !deliver_evidence_late {
            record_start(&pool, &attempt, started_at).await;
        }
        AgentRunRecord::record_projection_failure_and_advance_cursor(
            &pool,
            run.agent_run_id,
            attempt.run_attempt_id,
            1,
            "fixture",
            "isolated Started projection",
        )
        .await
        .unwrap();
        let plan = if with_plan {
            let (plan, attempt) = linked_run(&pool, issue, "parallel-plan", Plan).await;
            lifecycle(&pool, &plan, &attempt, 1, AgentRunStatus::Running, true).await;
            Some((plan, attempt))
        } else {
            None
        };

        lifecycle(&pool, &run, &attempt, 2, wait, true).await;
        assert_eq!(
            board_status(&pool, issue).await,
            if deliver_evidence_late {
                "Ready"
            } else {
                "In Progress"
            },
        );
        if edit_during_wait {
            manual_status(&pool, issue, "Ready").await;
        }
        if deliver_evidence_late {
            record_start(&pool, &attempt, started_at).await;
        }
        if let Some((plan, attempt)) = plan.as_ref().filter(|_| plan_finishes_first) {
            lifecycle(&pool, plan, attempt, 2, AgentRunStatus::Succeeded, false).await;
            assert_eq!(board_status(&pool, issue).await, "In Progress");
        }
        lifecycle(&pool, &run, &attempt, 3, AgentRunStatus::AuditFailed, true).await;
        if let Some((plan, attempt)) = plan.as_ref().filter(|_| !plan_finishes_first) {
            assert_eq!(board_status(&pool, issue).await, "In Progress");
            lifecycle(&pool, plan, attempt, 2, AgentRunStatus::Succeeded, false).await;
        }
        assert_eq!(
            board_status(&pool, issue).await,
            if edit_during_wait {
                "Ready"
            } else {
                "In Review"
            },
        );
        let run = AgentRunRecord::find(&pool, run.agent_run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.status, AgentRunStatus::AuditFailed);
        assert_eq!(run.projection_status, ProjectionStatus::ProjectionDegraded);
    }
}

#[tokio::test]
async fn kanban_degraded_resume_can_apply_start_evidence_received_during_wait() {
    use executors::profile::ExecutionMode::Code;

    for (started_notification, manually_changed, evidence_after_resume) in [
        (true, false, false),
        (false, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        let pool = setup_pool().await;
        let (_, workspace) = insert_anchors(&pool).await;
        let issue = board_fixture(&pool, workspace).await;
        let (run, attempt) = linked_run(&pool, issue, "quarantined-before-resume", Code).await;
        lifecycle(&pool, &run, &attempt, 1, AgentRunStatus::Starting, false).await;
        let started_at = Utc::now();
        AgentRunRecord::record_projection_failure_and_advance_cursor(
            &pool,
            run.agent_run_id,
            attempt.run_attempt_id,
            1,
            "fixture",
            "isolated Started projection",
        )
        .await
        .unwrap();
        lifecycle(
            &pool,
            &run,
            &attempt,
            2,
            AgentRunStatus::AwaitingInput,
            true,
        )
        .await;
        assert_eq!(board_status(&pool, issue).await, "Ready");
        if manually_changed {
            manual_status(&pool, issue, "Done").await;
        }
        if !evidence_after_resume {
            record_start(&pool, &attempt, started_at).await;
        }

        let mut running = event(&run, &attempt, 3);
        running.timestamp = if started_notification {
            started_at
        } else {
            started_at + chrono::Duration::seconds(1)
        };
        AgentEventRecord::append_and_project_host_batch(
            &pool,
            &[running],
            &[],
            &[],
            attempt.run_attempt_id,
            3,
        )
        .await
        .unwrap();
        assert_eq!(
            board_status(&pool, issue).await,
            if manually_changed {
                "Done"
            } else if evidence_after_resume {
                "Ready"
            } else {
                "In Progress"
            },
        );
        if evidence_after_resume {
            record_start(&pool, &attempt, started_at).await;
        }
        lifecycle(&pool, &run, &attempt, 4, AgentRunStatus::AuditFailed, true).await;
        assert_eq!(
            board_status(&pool, issue).await,
            if manually_changed {
                "Done"
            } else {
                "In Review"
            },
        );
        let run = AgentRunRecord::find(&pool, run.agent_run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.status, AgentRunStatus::AuditFailed);
        assert_eq!(run.projection_status, ProjectionStatus::ProjectionDegraded);
    }
}

#[tokio::test]
async fn kanban_upgrade_guards_unprojected_old_starts_and_preserves_existing_owner() {
    use executors::profile::ExecutionMode::{Code, Review};

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    setup_schema_before_kanban_start_guard(&pool).await;
    let (_, workspace) = insert_anchors(&pool).await;
    let issue = board_fixture(&pool, workspace).await;
    let (stale, stale_attempt) = linked_run(&pool, issue, "old-implementation", Code).await;
    let (fresh, fresh_attempt) = linked_run(&pool, issue, "new-study", Review).await;
    record_start(&pool, &stale_attempt, Utc::now()).await;
    // Apply the old same-column manual update, which did not record a timestamp.
    sqlx::query("UPDATE local_issues SET status_id=status_id, agent_status_owner=NULL WHERE id=?")
        .bind(issue)
        .execute(&pool)
        .await
        .unwrap();

    let (_, workspace) = insert_anchors(&pool).await;
    let owned_issue = board_fixture(&pool, workspace).await;
    let (owner, owner_attempt) = linked_run(&pool, owned_issue, "old-owner", Code).await;
    record_start(&pool, &owner_attempt, Utc::now()).await;
    // Model the persisted ownership independently of a pending projection.
    sqlx::query("UPDATE local_issues SET status_id=(SELECT id FROM local_project_statuses WHERE project_id=local_issues.project_id AND kind='in_progress') WHERE id=?")
        .bind(owned_issue).execute(&pool).await.unwrap();
    sqlx::query("UPDATE local_issues SET agent_status_owner=? WHERE id=?")
        .bind(owner_attempt.run_attempt_id)
        .bind(owned_issue)
        .execute(&pool)
        .await
        .unwrap();

    migrate_kanban_start_guard(&pool).await;
    lifecycle(
        &pool,
        &stale,
        &stale_attempt,
        1,
        AgentRunStatus::Running,
        true,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "Ready");
    lifecycle(
        &pool,
        &fresh,
        &fresh_attempt,
        1,
        AgentRunStatus::Running,
        false,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "In Progress");
    lifecycle(
        &pool,
        &fresh,
        &fresh_attempt,
        2,
        AgentRunStatus::Succeeded,
        false,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "Ready");
    lifecycle(
        &pool,
        &stale,
        &stale_attempt,
        2,
        AgentRunStatus::Failed,
        true,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "Ready");
    lifecycle(
        &pool,
        &owner,
        &owner_attempt,
        1,
        AgentRunStatus::AuditFailed,
        true,
    )
    .await;
    assert_eq!(board_status(&pool, owned_issue).await, "In Review");
}

#[tokio::test]
async fn kanban_upgrade_preserves_manual_edit_before_a_projected_run_degrades() {
    use executors::profile::ExecutionMode::{Code, Goal};

    let pool = setup_pool().await;
    let (_, workspace) = insert_anchors(&pool).await;
    let issue = board_fixture(&pool, workspace).await;
    let (old, old_attempt) = linked_run(&pool, issue, "already-projected", Code).await;
    lifecycle(&pool, &old, &old_attempt, 1, AgentRunStatus::Running, true).await;
    assert_eq!(board_status(&pool, issue).await, "In Progress");
    let (_, workspace) = insert_anchors(&pool).await;
    let owned_issue = board_fixture(&pool, workspace).await;
    let (peer, peer_attempt) = linked_run(&pool, owned_issue, "legacy-peer", Code).await;
    let (owner, owner_attempt) = linked_run(&pool, owned_issue, "legacy-owner", Goal).await;
    lifecycle(&pool, &peer, &peer_attempt, 1, AgentRunStatus::Running, true).await;
    lifecycle(&pool, &owner, &owner_attempt, 1, AgentRunStatus::Running, true).await;
    AgentRunRecord::record_projection_failure_and_advance_cursor(
        &pool,
        peer.agent_run_id,
        peer_attempt.run_attempt_id,
        2,
        "fixture",
        "later projection failure before upgrade",
    )
    .await
    .unwrap();

    // Recreate the old manual assignment and remove the upgrade-only marker
    // before applying the migration to the already projected Started.
    sqlx::query("UPDATE local_issues SET status_id=(SELECT id FROM local_project_statuses WHERE project_id=local_issues.project_id AND kind='done') WHERE id=?")
        .bind(issue).execute(&pool).await.unwrap();
    sqlx::query("ALTER TABLE agent_process_registry DROP COLUMN kanban_start_at_upgrade")
        .execute(&pool)
        .await
        .unwrap();
    migrate_kanban_start_guard(&pool).await;
    AgentRunRecord::record_projection_failure_and_advance_cursor(
        &pool,
        old.agent_run_id,
        old_attempt.run_attempt_id,
        2,
        "fixture",
        "first degradation after upgrade",
    )
    .await
    .unwrap();
    lifecycle(
        &pool,
        &old,
        &old_attempt,
        2,
        AgentRunStatus::AuditFailed,
        true,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "Done");

    lifecycle(&pool, &owner, &owner_attempt, 2, AgentRunStatus::Failed, true).await;
    assert_eq!(board_status(&pool, owned_issue).await, "In Progress");
    lifecycle(&pool, &peer, &peer_attempt, 2, AgentRunStatus::Succeeded, true).await;
    assert_eq!(board_status(&pool, owned_issue).await, "In Review");

    let (fresh, fresh_attempt) = linked_run(&pool, issue, "fresh-after-upgrade", Goal).await;
    lifecycle(
        &pool,
        &fresh,
        &fresh_attempt,
        1,
        AgentRunStatus::Running,
        true,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "In Progress");
    lifecycle(
        &pool,
        &fresh,
        &fresh_attempt,
        2,
        AgentRunStatus::Failed,
        true,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "In Review");
}

#[tokio::test]
async fn kanban_study_does_not_restore_an_invalid_column() {
    use executors::profile::ExecutionMode::Plan;

    let pool = setup_pool().await;
    let (_, workspace) = insert_anchors(&pool).await;
    let issue = board_fixture(&pool, workspace).await;
    let (run, attempt) = linked_run(&pool, issue, "study", Plan).await;
    lifecycle(&pool, &run, &attempt, 1, AgentRunStatus::Running, true).await;
    sqlx::query("DELETE FROM local_project_statuses WHERE id = (SELECT agent_status_return_id FROM local_issues WHERE id=?)")
        .bind(issue).execute(&pool).await.unwrap();
    lifecycle(&pool, &run, &attempt, 2, AgentRunStatus::Succeeded, true).await;
    assert_eq!(board_status(&pool, issue).await, "In Progress");
    let owner: Option<Uuid> =
        sqlx::query_scalar("SELECT agent_status_owner FROM local_issues WHERE id=?")
            .bind(issue)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(owner, None);
}

#[tokio::test]
async fn kanban_legacy_failed_owner_settles_after_the_next_study() {
    use executors::profile::ExecutionMode::{Code, Review};

    let pool = setup_pool().await;
    let (_, workspace) = insert_anchors(&pool).await;
    let issue = board_fixture(&pool, workspace).await;
    let (code, code_attempt) = linked_run(&pool, issue, "legacy-code", Code).await;
    lifecycle(
        &pool,
        &code,
        &code_attempt,
        1,
        AgentRunStatus::Running,
        true,
    )
    .await;
    lifecycle(&pool, &code, &code_attempt, 2, AgentRunStatus::Failed, true).await;
    // Recreate the card and owner left by the old failure policy.
    sqlx::query("UPDATE local_issues SET status_id=(SELECT id FROM local_project_statuses WHERE kind='in_progress') WHERE id=?")
        .bind(issue).execute(&pool).await.unwrap();
    sqlx::query("UPDATE local_issues SET agent_status_owner=? WHERE id=?")
        .bind(code_attempt.run_attempt_id)
        .bind(issue)
        .execute(&pool)
        .await
        .unwrap();
    let (review, review_attempt) = linked_run(&pool, issue, "review", Review).await;
    lifecycle(
        &pool,
        &review,
        &review_attempt,
        1,
        AgentRunStatus::Running,
        true,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "In Progress");
    lifecycle(
        &pool,
        &review,
        &review_attempt,
        2,
        AgentRunStatus::Succeeded,
        true,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "In Review");
}

#[tokio::test]
async fn todo_rejects_new_runs_and_rechecks_deferred_process_reservation() {
    use executors::{executors::BaseCodingAgent, profile::ExecutionMode};

    let pool = setup_pool().await;
    let (session, workspace) = insert_anchors(&pool).await;
    let issue = board_fixture(&pool, workspace).await;
    let (request, mut attempt) = requests(session, workspace, "deferred-code");
    attempt.executor_config.execution_mode = Some(ExecutionMode::Code);
    AgentRunRecord::persist_identity_with_launch(&pool, &request, &attempt, true)
        .await
        .unwrap();
    lifecycle(
        &pool,
        &request,
        &attempt,
        1,
        AgentRunStatus::Starting,
        false,
    )
    .await;
    manual_status(&pool, issue, "TODO").await;

    let reserved = AgentRunRecord::reserve_process_host(
        &pool,
        attempt.run_attempt_id,
        "fixture",
        "fixture",
        Uuid::new_v4(),
    )
    .await;
    assert!(matches!(
        reserved,
        Err(AgentRuntimePersistenceError::TodoRequiresReview)
    ));
    let endpoint: Option<String> = sqlx::query_scalar(
        "SELECT host_endpoint FROM agent_process_registry WHERE run_attempt_id=?",
    )
    .bind(attempt.run_attempt_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(endpoint.is_none());

    for (index, mode) in [
        None,
        Some(ExecutionMode::Code),
        Some(ExecutionMode::Plan),
        Some(ExecutionMode::Goal),
    ]
    .into_iter()
    .enumerate()
    {
        let (request, mut attempt) = requests(session, workspace, &format!("new-{index}"));
        attempt.executor_config.execution_mode = mode;
        assert!(matches!(
            AgentRunRecord::persist_identity_before_launch(&pool, &request, &attempt).await,
            Err(AgentRuntimePersistenceError::TodoRequiresReview)
        ));
    }
    for engine in [BaseCodingAgent::Codex, BaseCodingAgent::ClaudeCode] {
        let (mut request, mut attempt) = requests(session, workspace, &format!("review-{engine}"));
        attempt.executor_config.executor = engine;
        attempt.executor_config.execution_mode = Some(ExecutionMode::Review);
        request.provider_id = engine.to_string().to_ascii_lowercase();
        request.runtime_profile_id = attempt.executor_config.profile_id().cache_key();
        attempt
            .runtime_profile_id
            .clone_from(&request.runtime_profile_id);
        attempt.provider_id.clone_from(&request.provider_id);
        attempt
            .capability_snapshot
            .provider_id
            .clone_from(&request.provider_id);
        attempt
            .capability_snapshot
            .runtime_profile_id
            .clone_from(&request.runtime_profile_id);
        AgentRunRecord::persist_identity_before_launch(&pool, &request, &attempt)
            .await
            .unwrap();
    }
    assert_eq!(board_status(&pool, issue).await, "TODO");
}

#[tokio::test]
async fn todo_review_ownership_keeps_all_launch_paths_review_only() {
    use executors::profile::ExecutionMode::{Code, Goal, Plan, Review};

    let pool = setup_pool().await;
    let (_, workspace) = insert_anchors(&pool).await;
    let issue = board_fixture(&pool, workspace).await;
    let project_id: Uuid = sqlx::query_scalar("SELECT project_id FROM local_issues WHERE id=?")
        .bind(issue)
        .fetch_one(&pool)
        .await
        .unwrap();
    let (code, code_attempt) = linked_run(&pool, issue, "before-todo", Code).await;
    let (late, late_attempt) = linked_run(&pool, issue, "late-start", Code).await;
    manual_status(&pool, issue, "TODO").await;
    let (review, review_attempt) = linked_run(&pool, issue, "review-owner", Review).await;
    let (peer, peer_attempt) = linked_run(&pool, issue, "parallel-review", Review).await;
    lifecycle(
        &pool,
        &review,
        &review_attempt,
        1,
        AgentRunStatus::Starting,
        true,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "TODO");

    lifecycle(
        &pool,
        &review,
        &review_attempt,
        2,
        AgentRunStatus::Running,
        true,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "In Progress");
    for mode in [None, Some(Code), Some(Plan), Some(Goal)] {
        let (mut request, mut attempt) =
            requests(peer.session_id, peer.workspace.workspace_id, "blocked");
        request.intent = executors::runtime::AgentRunIntent::FollowUp;
        attempt.executor_config.execution_mode = mode;
        assert!(matches!(
            AgentRunRecord::persist_identity_before_launch(&pool, &request, &attempt).await,
            Err(AgentRuntimePersistenceError::TodoRequiresReview)
        ));
        assert!(matches!(
            check_issue_run_mode(
                &mut *pool.acquire().await.unwrap(),
                RunIssue::Explicit {
                    project_id,
                    issue_id: issue
                },
                mode.unwrap_or(Code),
            )
            .await,
            Err(AgentRuntimePersistenceError::TodoRequiresReview)
        ));
    }
    assert!(matches!(
        AgentRunRecord::check_pending_launch_issue(
            &mut *pool.acquire().await.unwrap(),
            code_attempt.run_attempt_id,
        )
        .await,
        Err(AgentRuntimePersistenceError::TodoRequiresReview)
    ));
    let mut retry = code_attempt.clone();
    retry.attempt_number = 2;
    retry.run_attempt_id = Uuid::new_v4();
    retry.idempotency_key = "before-todo:attempt:2".into();
    assert!(matches!(
        AgentRunRecord::persist_retry_attempt_before_launch(&pool, &code, &retry).await,
        Err(AgentRuntimePersistenceError::TodoRequiresReview)
    ));

    // A non-review launch admitted before the manual change may have a late
    // event. It cannot take ownership or keep the card after the reviews end.
    lifecycle(
        &pool,
        &late,
        &late_attempt,
        1,
        AgentRunStatus::Running,
        true,
    )
    .await;
    lifecycle(
        &pool,
        &peer,
        &peer_attempt,
        1,
        AgentRunStatus::Running,
        true,
    )
    .await;
    lifecycle(
        &pool,
        &review,
        &review_attempt,
        3,
        AgentRunStatus::Succeeded,
        true,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "In Progress");
    lifecycle(
        &pool,
        &peer,
        &peer_attempt,
        2,
        AgentRunStatus::Crashed,
        true,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "TODO");
    lifecycle(&pool, &late, &late_attempt, 2, AgentRunStatus::Failed, true).await;
    assert_eq!(board_status(&pool, issue).await, "TODO");

    let (failed, failed_attempt) = linked_run(&pool, issue, "unstarted-review", Review).await;
    lifecycle(
        &pool,
        &failed,
        &failed_attempt,
        1,
        AgentRunStatus::Failed,
        true,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "TODO");
    let (adopted, adopted_attempt) = linked_run(&pool, issue, "explicit-adoption", Review).await;
    lifecycle(
        &pool,
        &adopted,
        &adopted_attempt,
        1,
        AgentRunStatus::Running,
        true,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "In Progress");
    manual_status(&pool, issue, "Ready").await;
    AgentRunRecord::check_pending_launch_issue(
        &mut *pool.acquire().await.unwrap(),
        code_attempt.run_attempt_id,
    )
    .await
    .unwrap();
    lifecycle(
        &pool,
        &adopted,
        &adopted_attempt,
        2,
        AgentRunStatus::Succeeded,
        true,
    )
    .await;
    assert_eq!(board_status(&pool, issue).await, "Ready");
}

#[tokio::test]
async fn todo_review_unlink_restores_after_the_last_linked_review() {
    use executors::profile::ExecutionMode::Review;

    for peer_phase in [
        None,
        Some(AgentRunStatus::Running),
        Some(AgentRunStatus::Starting),
    ] {
        let pool = setup_pool().await;
        let (_, workspace) = insert_anchors(&pool).await;
        let issue = board_fixture(&pool, workspace).await;
        let manual_edit = Utc::now() - chrono::Duration::seconds(1);
        manual_status_at(&pool, issue, "TODO", manual_edit).await;
        sqlx::query("INSERT INTO local_issues(id,project_id,status_id,sort_order) SELECT ?,project_id,status_id,-100 FROM local_issues WHERE id=?")
            .bind(Uuid::new_v4()).bind(issue).execute(&pool).await.unwrap();
        let (owner, attempt) = linked_run(&pool, issue, "detached-owner", Review).await;
        lifecycle(&pool, &owner, &attempt, 1, AgentRunStatus::Running, true).await;
        let peer = if let Some(phase) = peer_phase {
            let (peer, attempt) = linked_run(&pool, issue, "remaining-review", Review).await;
            lifecycle(&pool, &peer, &attempt, 1, phase, true).await;
            Some((peer, attempt))
        } else {
            None
        };

        unlink_workspace_from_issue(&pool, owner.workspace.workspace_id)
            .await
            .unwrap();
        let expected = if peer.is_some() {
            Some(attempt.run_attempt_id)
        } else {
            None
        };
        let saved_owner: Option<Uuid> =
            sqlx::query_scalar("SELECT agent_status_owner FROM local_issues WHERE id = ?")
                .bind(issue)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(saved_owner, expected);
        if let Some((peer, attempt)) = peer {
            assert_eq!(board_status(&pool, issue).await, "In Progress");
            let mut sequence = 2;
            if peer_phase == Some(AgentRunStatus::Starting) {
                // The pending review is still related when its delayed Started
                // shows that it did not qualify to acquire ownership.
                record_start(&pool, &attempt, manual_edit - chrono::Duration::seconds(1)).await;
                lifecycle(
                    &pool,
                    &peer,
                    &attempt,
                    sequence,
                    AgentRunStatus::Running,
                    true,
                )
                .await;
                assert_eq!(board_status(&pool, issue).await, "In Progress");
                sequence += 1;
            }
            let mut terminal = event(&peer, &attempt, sequence);
            terminal.payload = AgentEventPayload::LifecycleChanged {
                status: AgentRunStatus::Cancelled,
            };
            assert_eq!(
                AgentEventRecord::append_and_project(&pool, &terminal)
                    .await
                    .unwrap(),
                ReducerApply::Applied
            );
            assert_eq!(
                AgentEventRecord::append_and_project(&pool, &terminal)
                    .await
                    .unwrap(),
                ReducerApply::Duplicate
            );
        }
        assert_eq!(board_status(&pool, issue).await, "TODO");
        assert_eq!(board_rank(&pool, issue).await, -101.0);
    }
}

#[tokio::test]
async fn todo_review_restores_after_the_terminal_owners_workspace_is_deleted() {
    use executors::profile::ExecutionMode::Review;

    let pool = setup_pool().await;
    let (_, workspace) = insert_anchors(&pool).await;
    let issue = board_fixture(&pool, workspace).await;
    manual_status(&pool, issue, "TODO").await;
    let (owner, attempt) = linked_run(&pool, issue, "deleted-owner", Review).await;
    let (peer, peer_attempt) = linked_run(&pool, issue, "remaining-review", Review).await;
    lifecycle(&pool, &owner, &attempt, 1, AgentRunStatus::Running, true).await;
    lifecycle(&pool, &owner, &attempt, 2, AgentRunStatus::Succeeded, true).await;

    // The Workspace deletion path deletes runs and sessions before deleting
    // the workspace itself, which cascades to the link.
    let mut tx = pool.begin().await.unwrap();
    for query in [
        "DELETE FROM agent_runs WHERE workspace_id = ?",
        "DELETE FROM sessions WHERE workspace_id = ?",
        "DELETE FROM workspaces WHERE id = ?",
    ] {
        sqlx::query(query)
            .bind(owner.workspace.workspace_id)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    assert_eq!(board_status(&pool, issue).await, "In Progress");
    lifecycle(&pool, &peer, &peer_attempt, 1, AgentRunStatus::Failed, true).await;
    assert_eq!(board_status(&pool, issue).await, "TODO");
}

#[tokio::test]
async fn todo_review_unlink_of_last_peer_settles_terminal_owner_unless_manually_moved() {
    use executors::profile::ExecutionMode::Review;

    for (manual, unlink_owner) in [(false, false), (true, false), (false, true)] {
        let pool = setup_pool().await;
        let (_, workspace) = insert_anchors(&pool).await;
        let issue = board_fixture(&pool, workspace).await;
        manual_status(&pool, issue, "TODO").await;
        let (owner, attempt) = linked_run(&pool, issue, "terminal-owner", Review).await;
        let (peer, peer_attempt) = linked_run(&pool, issue, "last-peer", Review).await;
        lifecycle(&pool, &owner, &attempt, 1, AgentRunStatus::Running, true).await;
        lifecycle(&pool, &owner, &attempt, 2, AgentRunStatus::Succeeded, true).await;
        assert_eq!(board_status(&pool, issue).await, "In Progress");
        if manual {
            manual_status(&pool, issue, "Ready").await;
        }
        let detached = if unlink_owner { &owner } else { &peer };
        unlink_workspace_from_issue(&pool, detached.workspace.workspace_id)
            .await
            .unwrap();
        if unlink_owner {
            assert_eq!(board_status(&pool, issue).await, "In Progress");
        }
        lifecycle(&pool, &peer, &peer_attempt, 1, AgentRunStatus::Failed, true).await;
        assert_eq!(
            board_status(&pool, issue).await,
            if manual { "Ready" } else { "TODO" }
        );
    }
}

#[tokio::test]
async fn unknown_historical_run_cannot_drive_or_hold_board_transitions() {
    let pool = setup_pool().await;
    let (session, workspace) = insert_anchors(&pool).await;
    let issue = board_fixture(&pool, workspace).await;
    let (code, code_attempt) = requests(session, workspace, "known-code");
    AgentRunRecord::persist_identity_before_launch(&pool, &code, &code_attempt).await.unwrap();
    let (unknown, unknown_attempt) = requests(session, workspace, "historical-unknown");
    AgentRunRecord::persist_identity_before_launch(&pool, &unknown, &unknown_attempt).await.unwrap();
    sqlx::query("UPDATE agent_runs SET execution_mode=NULL WHERE id=?")
        .bind(unknown.agent_run_id).execute(&pool).await.unwrap();
    let now = Utc::now();
    record_start(&pool, &code_attempt, now).await;
    record_start(&pool, &unknown_attempt, now + chrono::Duration::seconds(1)).await;
    lifecycle(&pool, &unknown, &unknown_attempt, 1, AgentRunStatus::Running, true).await;
    assert_eq!(board_status(&pool, issue).await, "Ready");
    lifecycle(&pool, &code, &code_attempt, 1, AgentRunStatus::Running, true).await;
    assert_eq!(board_status(&pool, issue).await, "In Progress");
    lifecycle(&pool, &code, &code_attempt, 2, AgentRunStatus::Succeeded, true).await;
    assert_eq!(board_status(&pool, issue).await, "In Review");
    lifecycle(&pool, &unknown, &unknown_attempt, 2, AgentRunStatus::Succeeded, true).await;
    assert_eq!(board_status(&pool, issue).await, "In Review");
}

#[tokio::test]
async fn dedicated_claude_review_conflict_is_rejected_before_identity_persistence() {
    use executors::{executors::{BaseCodingAgent, provider_adapter::DirectProvider}, profile::{ExecutionMode, ExecutorConfig}};

    let pool = setup_pool().await;
    let (session, workspace) = insert_anchors(&pool).await;
    let issue = board_fixture(&pool, workspace).await;
    manual_status(&pool, issue, "TODO").await;
    for (key, mode) in [("conflict", Some(ExecutionMode::Code)), ("omitted", None), ("explicit", Some(ExecutionMode::Review))] {
        let (mut request, mut attempt) = requests(session, workspace, key);
        request.intent = AgentRunIntent::Review;
        request.provider_id = DirectProvider::ClaudeCode.id().into();
        attempt.executor_config = ExecutorConfig::new(BaseCodingAgent::ClaudeCode);
        attempt.executor_config.execution_mode = mode;
        request.runtime_profile_id = attempt.executor_config.profile_id().cache_key();
        attempt.provider_id = request.provider_id.clone();
        attempt.runtime_profile_id = request.runtime_profile_id.clone();
        attempt.capability_snapshot = DirectProvider::ClaudeCode.capabilities(&request.runtime_profile_id);
        let admission = AgentRunRecord::persist_identity_before_launch(&pool, &request, &attempt).await;
        if mode == Some(ExecutionMode::Code) {
            assert!(matches!(admission, Err(AgentRuntimePersistenceError::InvalidReviewMode(_))));
            assert!(AgentRunRecord::find(&pool, request.agent_run_id).await.unwrap().is_none());
        } else {
            admission.unwrap();
            let mode: String = sqlx::query_scalar("SELECT execution_mode FROM agent_runs WHERE id=?")
                .bind(request.agent_run_id).fetch_one(&pool).await.unwrap();
            assert_eq!(mode, "review");
        }
    }
    assert_eq!(board_status(&pool, issue).await, "TODO");
}
