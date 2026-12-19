//! OpenWiki proof joins all durable attempts, not just available/latest audits.
use std::path::Path;

use anyhow::{Context, ensure};
use db::models::agent_runtime::{
    AgentProcessRegistryRecord, AgentRunAttemptRecord, AgentRunRecord, NativeAuditStreamRecord,
    is_released_reservation,
};
use executors::runtime::{AgentRunStatus, NativeAuditReader};
use services::services::openwiki::completion::{CompletionPolicy, WikiCompletionProof};
use sqlx::SqlitePool;
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
#[error("Waiting for the OpenWiki Run to finish")]
pub(crate) struct CompletionPending;

#[derive(Debug, thiserror::Error)]
#[error("OpenWiki cleanup is unconfirmed; maintenance remains fenced: {0}")]
pub(crate) struct MaintenanceFenced(pub String);

/// Require a settled writer for each attempt before maintenance cleanup.
/// Execution and audit proof for publication are checked separately.
pub(crate) async fn ensure_writers_settled(
    pool: &SqlitePool,
    run: &AgentRunRecord,
) -> anyhow::Result<Vec<(AgentRunAttemptRecord, AgentProcessRegistryRecord)>> {
    let attempts: Vec<AgentRunAttemptRecord> = sqlx::query_as(
        "SELECT * FROM agent_run_attempts WHERE agent_run_id = ? ORDER BY attempt_number",
    )
    .bind(run.id)
    .fetch_all(pool)
    .await?;
    if attempts.is_empty() || !run.status.is_terminal() {
        return Err(MaintenanceFenced("Missing attempts or active AgentRun".into()).into());
    }
    let mut settled = Vec::with_capacity(attempts.len());
    for attempt in attempts {
        let process: Option<AgentProcessRegistryRecord> =
            sqlx::query_as("SELECT * FROM agent_process_registry WHERE run_attempt_id = ?")
                .bind(attempt.id)
                .fetch_optional(pool)
                .await?;
        if let Some(process) = process {
            // Historical unstarted reservations predate not_started. They
            // support cleanup only and cannot supply a writer audit.
            let unspawned = attempt.status != AgentRunStatus::Succeeded
                && matches!(process.registry_status.as_str(), "reserved" | "not_started")
                && process.host_endpoint.is_none()
                && process.host_token.is_none()
                && process.host_pid.is_none()
                && process.pid.is_none();
            if is_released_reservation(attempt.status, &process.registry_status)
                || (attempt.status.is_terminal()
                    && (unspawned
                        || (process.registry_status == "exited"
                            && process.observed_exited_at.is_some())))
            {
                settled.push((attempt, process));
                continue;
            }
        }
        // A reserved endpoint may already have a live host: never infer exit
        // from provider PID absence alone.
        return Err(MaintenanceFenced(format!(
            "Attempt {} process exit is unconfirmed",
            attempt.id
        ))
        .into());
    }
    Ok(settled)
}

/// A maintenance writer can resume the same audited OpenWiki operation
/// across attempts. Ownership, non-overlap and explicit resumption of the same
/// Wiki run remain mandatory; an unfinished final operation still fails.
pub(crate) async fn resumable_writer_completion_proof(
    pool: &SqlitePool,
    run: &AgentRunRecord,
    attempts: &[(AgentRunAttemptRecord, AgentProcessRegistryRecord)],
    workspace_id: Uuid,
    workspace_path: &Path,
    root: &Path,
    policy: CompletionPolicy,
) -> anyhow::Result<WikiCompletionProof> {
    ensure!(
        run.workspace_id == workspace_id
            && run.status == AgentRunStatus::Succeeded
            && attempts
                .last()
                .is_some_and(|(attempt, _)| attempt.status == AgentRunStatus::Succeeded),
        "Latest OpenWiki attempt did not succeed"
    );
    let mut proof = WikiCompletionProof::new(policy);
    replay_writer_run(
        pool,
        run,
        attempts,
        &mut None,
        workspace_path,
        root,
        &mut proof,
    )
    .await?;
    proof.validate()?;
    Ok(proof)
}

/// Auto-merge owns one conversation across multiple AgentRuns. Never search
/// other sessions for a matching OpenWiki ID or accept a resumed ID on trust.
pub(crate) async fn conversation_completion_proof(
    pool: &SqlitePool,
    latest: &AgentRunRecord,
    owner: Uuid,
    workspace_id: Uuid,
    root: &Path,
) -> anyhow::Result<()> {
    ensure!(
        latest.status == AgentRunStatus::Succeeded && latest.workspace_id == workspace_id,
        "Latest OpenWiki writer did not succeed in the assigned workspace"
    );
    let runs: Vec<AgentRunRecord> =
        sqlx::query_as("SELECT * FROM agent_runs WHERE session_id = ? ORDER BY created_at, rowid")
            .bind(latest.session_id)
            .fetch_all(pool)
            .await?;
    ensure!(
        runs.last().map(|run| run.id) == Some(latest.id),
        "Stale OpenWiki conversation writer"
    );
    let mut proof = WikiCompletionProof::new(CompletionPolicy::Sync);
    let mut previous_exit = None;
    for run in &runs {
        ensure!(
            run.correlation_id == owner
                && run.workspace_id == latest.workspace_id
                && run.request_envelope.0.correlation_id == owner
                && run.request_envelope.0.session_id == latest.session_id,
            "OpenWiki conversation ownership mismatch"
        );
        let attempts = ensure_writers_settled(pool, run).await?;
        if run.id == latest.id {
            ensure!(
                attempts.last().unwrap().0.status == AgentRunStatus::Succeeded,
                "Latest OpenWiki attempt did not succeed"
            );
        }
        replay_writer_run(
            pool,
            run,
            &attempts,
            &mut previous_exit,
            Path::new(&latest.workspace_path),
            root,
            &mut proof,
        )
        .await?;
    }
    proof.validate()?;
    Ok(())
}

async fn replay_writer_run(
    pool: &SqlitePool,
    run: &AgentRunRecord,
    attempts: &[(AgentRunAttemptRecord, AgentProcessRegistryRecord)],
    previous_exit: &mut Option<chrono::DateTime<chrono::Utc>>,
    workspace_path: &Path,
    root: &Path,
    proof: &mut WikiCompletionProof,
) -> anyhow::Result<()> {
    ensure!(!attempts.is_empty(), "OpenWiki has no RunAttempts");

    for (index, (attempt, process)) in attempts.iter().enumerate() {
        let request = &attempt.request_envelope.0;
        request.validate_for_run(&run.request_envelope.0)?;
        ensure!(
            attempt.attempt_number == index as i64 + 1
                && attempt.agent_run_id == run.id
                && process.run_attempt_id == attempt.id
                && request.run_attempt_id == attempt.id
                && request.agent_run_id == run.id
                && request.session_id == run.session_id
                && request.turn_id == attempt.turn_id
                && i64::from(request.attempt_number) == attempt.attempt_number
                && request.workspace.workspace_id == run.workspace_id
                && Path::new(&run.workspace_path).canonicalize()?
                    == workspace_path.canonicalize()?,
            "OpenWiki attempt identity/sequence mismatch"
        );
        ensure!(
            attempt.status.is_terminal(),
            "Earlier OpenWiki attempt is still active"
        );
        // A released attempt cannot have executed a writer. Keep the last
        // actual exit across these gaps, including across AgentRun boundaries.
        if is_released_reservation(attempt.status, &process.registry_status) {
            continue;
        }
        ensure!(
            process.registry_status == "exited" && process.observed_exited_at.is_some(),
            "OpenWiki attempt {} process exit is unconfirmed",
            attempt.id
        );
        let started = process
            .process_started_at
            .context("OpenWiki writer start missing")?;
        if let Some(previous) = *previous_exit {
            ensure!(previous <= started, "OpenWiki attempts overlapped");
        }
        *previous_exit = process.observed_exited_at;
        let stream: NativeAuditStreamRecord =
            sqlx::query_as("SELECT * FROM native_audit_streams WHERE run_attempt_id = ?")
                .bind(attempt.id)
                .fetch_optional(pool)
                .await?
                .with_context(|| {
                    format!(
                        "OpenWiki attempt {} audit missing; side effects cannot be excluded",
                        attempt.id
                    )
                })?;
        let path = utils::assets::asset_dir().join(&stream.manifest_relative_path);
        let audit = NativeAuditReader::read(path.parent().context("Invalid audit path")?)
            .with_context(|| format!("OpenWiki attempt {} audit integrity failed", attempt.id))?;
        let manifest = audit.manifest();
        ensure!(
            stream.session_id == run.session_id
                && stream.agent_run_id == run.id
                && manifest.session_id == run.session_id
                && manifest.agent_run_id == run.id
                && manifest.run_attempt_id == attempt.id
                && manifest.turn_id == attempt.turn_id
                && i64::from(manifest.run_attempt_number) == attempt.attempt_number
                && manifest.provider_id == "codex"
                && request.provider_id == "codex"
                && Path::new(&request.workspace.path).canonicalize()?
                    == workspace_path.canonicalize()?
                && Path::new(&manifest.workspace_path).canonicalize()?
                    == workspace_path.canonicalize()?,
            "OpenWiki Native Audit identity does not match the delegated attempt"
        );
        let root_observed = proof
            .replay_continuation(&audit, root)
            .with_context(|| format!("OpenWiki attempt {} operation proof failed", attempt.id))?;
        ensure!(
            attempt.status != AgentRunStatus::Succeeded || root_observed,
            "Successful OpenWiki attempt has no audited root thread"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use executors::{executors::BaseCodingAgent, profile::ExecutorConfig, runtime::*};
    use serde_json::{Value, json};

    use super::*;

    struct Fixture {
        temp: tempfile::TempDir,
        pool: SqlitePool,
        request: AgentRunRequestEnvelope,
        attempts: Vec<RunAttemptRequest>,
    }

    impl Fixture {
        async fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let pool = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await
                .unwrap();
            sqlx::migrate!("../db/migrations").run(&pool).await.unwrap();
            let workspace_id = Uuid::new_v4();
            let session_id = Uuid::new_v4();
            sqlx::query("INSERT INTO workspaces (id, branch) VALUES (?, 'fixture')")
                .bind(workspace_id)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("INSERT INTO sessions (id, workspace_id) VALUES (?, ?)")
                .bind(session_id)
                .bind(workspace_id)
                .execute(&pool)
                .await
                .unwrap();
            let now = chrono::Utc::now();
            let request = AgentRunRequestEnvelope {
                schema_version: AGENT_REQUEST_SCHEMA_VERSION,
                literal_goal: false,
                graph_snapshot_id: None,
                payload_version: AGENT_REQUEST_PAYLOAD_VERSION,
                request_id: Uuid::new_v4(),
                idempotency_key: Uuid::new_v4().to_string(),
                session_id,
                agent_run_id: Uuid::new_v4(),
                turn_id: Uuid::new_v4(),
                correlation_id: Uuid::new_v4(),
                intent: AgentRunIntent::Initial,
                runtime_profile_id: ExecutorConfig::new(BaseCodingAgent::Codex)
                    .profile_id()
                    .cache_key(),
                provider_id: "codex".into(),
                workspace: WorkspaceReference {
                    workspace_id,
                    mode: WorkspaceMode::IsolatedWorktree,
                    path: temp.path().to_string_lossy().into_owned(),
                },
                input: CanonicalMessage {
                    message_id: Uuid::new_v4(),
                    role: AgentRuntimeMessageRole::User,
                    content: "OpenWiki fixture".into(),
                },
                created_at: now,
            };
            Self {
                temp,
                pool,
                request,
                attempts: vec![],
            }
        }

        async fn attempt(&mut self, frames: Option<Vec<Value>>) {
            let request = &self.request;
            let now = chrono::Utc::now();
            let attempt = RunAttemptRequest {
                schema_version: AGENT_REQUEST_SCHEMA_VERSION,
                payload_version: AGENT_REQUEST_PAYLOAD_VERSION,
                request_id: Uuid::new_v4(),
                idempotency_key: Uuid::new_v4().to_string(),
                session_id: request.session_id,
                agent_run_id: request.agent_run_id,
                turn_id: request.turn_id,
                run_attempt_id: Uuid::new_v4(),
                attempt_number: self.attempts.len() as u32 + 1,
                correlation_id: request.correlation_id,
                mode: RunAttemptMode::Launch,
                transport: AgentTransportKind::AppServerJsonrpc,
                runtime_profile_id: request.runtime_profile_id.clone(),
                provider_id: "codex".into(),
                workspace: request.workspace.clone(),
                capability_snapshot: CapabilitySnapshot {
                    schema_version: 1,
                    runtime_profile_id: request.runtime_profile_id.clone(),
                    provider_id: "codex".into(),
                    runtime_version: None,
                    protocol_version: None,
                    adapter_version: "fixture".into(),
                    resolved_at: now,
                    capabilities: vec![],
                },
                executor_config: ExecutorConfig::new(BaseCodingAgent::Codex),
                selected_skills: None,
                reset_to_message_id: None,
                provider_session: None,
                created_at: now,
            };
            if self.attempts.is_empty() {
                AgentRunRecord::persist_identity_before_launch(&self.pool, request, &attempt)
                    .await
                    .unwrap();
            } else {
                sqlx::query("UPDATE agent_runs SET status = 'failed' WHERE id = ?")
                    .bind(request.agent_run_id)
                    .execute(&self.pool)
                    .await
                    .unwrap();
                sqlx::query("UPDATE agent_run_attempts SET status = 'failed' WHERE agent_run_id = ? AND id != ?")
                    .bind(request.agent_run_id).bind(attempt.run_attempt_id).execute(&self.pool).await.unwrap();
                AgentRunRecord::persist_retry_attempt_before_launch(&self.pool, request, &attempt)
                    .await
                    .unwrap();
            }
            sqlx::query(
                "UPDATE agent_run_attempts SET status = 'succeeded', finished_at = ? WHERE id = ?",
            )
            .bind(now)
            .bind(attempt.run_attempt_id)
            .execute(&self.pool)
            .await
            .unwrap();
            sqlx::query("UPDATE agent_runs SET status = 'succeeded' WHERE id = ?")
                .bind(request.agent_run_id)
                .execute(&self.pool)
                .await
                .unwrap();
            sqlx::query("UPDATE agent_process_registry SET registry_status = 'exited', pid = 123, process_started_at = ?, observed_exited_at = ? WHERE run_attempt_id = ?")
                .bind(now).bind(now).bind(attempt.run_attempt_id).execute(&self.pool).await.unwrap();
            if let Some(frames) = frames {
                let mut writer = NativeAuditWriter::create_in(
                    self.temp.path(),
                    NativeAuditMetadata {
                        session_id: request.session_id,
                        agent_run_id: request.agent_run_id,
                        turn_id: request.turn_id,
                        run_attempt_id: attempt.run_attempt_id,
                        run_attempt_number: attempt.attempt_number,
                        provider_id: "codex".into(),
                        runtime_profile_id: request.runtime_profile_id.clone(),
                        workspace_path: request.workspace.path.clone(),
                        runtime_version: None,
                        protocol_version: None,
                        adapter_version: "fixture".into(),
                        mapper_version: "fixture".into(),
                        created_at: now,
                    },
                )
                .unwrap();
                let header =
                    json!({"id":3,"result":{"thread":{"id":"root"},"cwd":self.temp.path()}});
                for frame in std::iter::once(header).chain(frames) {
                    writer
                        .append_bytes(
                            NativeAuditDirection::Output,
                            NativeAuditChannel::Stdout,
                            "application/json",
                            Uuid::new_v4(),
                            &serde_json::to_vec(&frame).unwrap(),
                            None,
                        )
                        .unwrap();
                }
                let manifest = writer.close().unwrap();
                // Absolute test path keeps fixtures out of the user's asset tree.
                sqlx::query("INSERT INTO native_audit_streams (id, session_id, agent_run_id, run_attempt_id, audit_schema_version, adapter_version, mapper_version, manifest_relative_path, frames_relative_path, integrity_status) VALUES (?, ?, ?, ?, 1, 'fixture', 'fixture', ?, ?, 'complete')")
                    .bind(attempt.run_attempt_id).bind(request.session_id).bind(request.agent_run_id).bind(attempt.run_attempt_id)
                    .bind(self.temp.path().join(manifest.manifest_relative_path).to_str())
                    .bind(self.temp.path().join(manifest.frames_relative_path).to_str()).execute(&self.pool).await.unwrap();
            }
            self.attempts.push(attempt);
        }

        async fn proof(&self, policy: CompletionPolicy) -> anyhow::Result<WikiCompletionProof> {
            let run = AgentRunRecord::find(&self.pool, self.request.agent_run_id)
                .await?
                .unwrap();
            let attempts = ensure_writers_settled(&self.pool, &run).await?;
            resumable_writer_completion_proof(
                &self.pool,
                &run,
                &attempts,
                self.request.workspace.workspace_id,
                self.temp.path(),
                self.temp.path(),
                policy,
            )
            .await
        }

        fn operations(&self, modes: &[&str], finish_last: bool) -> Vec<Value> {
            let mut frames = vec![];
            for (index, mode) in modes.iter().enumerate() {
                let run = Uuid::new_v4();
                for (tool, args, result) in [
                    (
                        "openwiki_begin",
                        json!({"root":self.temp.path(),"mode":mode,"force":true}),
                        json!({"status":"active","root":self.temp.path(),"mode":mode,"runId":run,"resumed":false}),
                    ),
                    (
                        "openwiki_finish",
                        json!({"runId":run}),
                        json!({"status":"complete"}),
                    ),
                ] {
                    if tool == "openwiki_finish" && index == modes.len() - 1 && !finish_last {
                        continue;
                    }
                    let id = Uuid::new_v4();
                    for method in ["item/started", "item/completed"] {
                        frames.push(json!({"method":method,"params":{"threadId":"root","item":{
                            "id":id,"type":"mcpToolCall","server":"openwiki","tool":tool,"arguments":args,
                            "result":{"structuredContent":result},"error":null,"status":"completed"
                        }}}));
                    }
                }
            }
            frames
        }
    }

    #[tokio::test]
    async fn conversation_accepts_fresh_update_and_public_noop() {
        for noop in [false, true] {
            let mut f = Fixture::new().await;
            let frames = if noop {
                let mut frames = f.operations(&["update"], false);
                for frame in &mut frames {
                    let item = &mut frame["params"]["item"];
                    item["arguments"].as_object_mut().unwrap().remove("force");
                    item["result"]["structuredContent"] =
                        json!({"root":f.temp.path(),"mode":"update","status":"noop"});
                }
                frames
            } else {
                f.operations(&["update"], true)
            };
            f.attempt(Some(frames)).await;
            let run = AgentRunRecord::find(&f.pool, f.request.agent_run_id)
                .await
                .unwrap()
                .unwrap();
            conversation_completion_proof(
                &f.pool,
                &run,
                f.request.correlation_id,
                f.request.workspace.workspace_id,
                f.temp.path(),
            )
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn conversation_resumes_owned_run_and_rejects_invalid_history() {
        for mutation in [
            "valid",
            "cancelled",
            "failed",
            "owner",
            "session",
            "workspace",
            "foreign_workspace",
            "missing",
            "corrupt",
            "closed",
            "replaced",
            "no_resume",
            "unfinished",
            "source",
            "running",
            "overlap",
        ] {
            let mut f = Fixture::new().await;
            let owner = f.request.correlation_id;
            let mut first = f.operations(&["update"], false);
            let wiki_id =
                first[1]["params"]["item"]["result"]["structuredContent"]["runId"].clone();
            if mutation == "closed" {
                let mut finish = f.operations(&["update"], true).split_off(2);
                for frame in &mut finish {
                    frame["params"]["item"]["arguments"]["runId"] = wiki_id.clone();
                }
                first.extend(finish);
            }
            f.attempt(Some(first)).await;
            let first_attempt = f.attempts[0].run_attempt_id;
            if matches!(mutation, "cancelled" | "failed") {
                sqlx::query("UPDATE agent_runs SET status=? WHERE id=?")
                    .bind(mutation)
                    .bind(f.request.agent_run_id)
                    .execute(&f.pool)
                    .await
                    .unwrap();
                sqlx::query("UPDATE agent_run_attempts SET status=? WHERE id=?")
                    .bind(mutation)
                    .bind(first_attempt)
                    .execute(&f.pool)
                    .await
                    .unwrap();
            }

            if mutation == "running" {
                sqlx::query("UPDATE agent_process_registry SET registry_status='running', observed_exited_at=NULL")
                    .execute(&f.pool).await.unwrap();
            }
            if mutation == "missing" {
                sqlx::query("DELETE FROM native_audit_streams")
                    .execute(&f.pool)
                    .await
                    .unwrap();
            }
            if mutation == "corrupt" {
                let path: String = sqlx::query_scalar(
                    "SELECT frames_relative_path FROM native_audit_streams WHERE run_attempt_id=?",
                )
                .bind(first_attempt)
                .fetch_one(&f.pool)
                .await
                .unwrap();
                std::fs::write(path, "corrupt").unwrap();
            }
            f.request.agent_run_id = Uuid::new_v4();
            f.request.request_id = Uuid::new_v4();
            f.request.idempotency_key = Uuid::new_v4().to_string();
            f.request.turn_id = Uuid::new_v4();
            f.request.created_at = chrono::Utc::now();
            f.attempts.clear();
            let mut second = f.operations(&["update"], true);
            for frame in &mut second {
                let item = &mut frame["params"]["item"];
                if item["tool"] == "openwiki_begin" {
                    item["result"]["structuredContent"]["runId"] = wiki_id.clone();
                    item["result"]["structuredContent"]["resumed"] = json!(true);
                    if mutation == "replaced" {
                        item["result"]["structuredContent"]["runId"] = json!(Uuid::new_v4());
                    }
                    if mutation == "source" {
                        item["result"]["structuredContent"]["sourceChanged"] = json!(true);
                    }
                } else {
                    item["arguments"]["runId"] = wiki_id.clone();
                }
            }
            if mutation == "no_resume" {
                second.drain(..2);
            }
            if mutation == "unfinished" {
                second.truncate(2);
            }
            f.attempt(Some(second)).await;
            match mutation {
                "owner" => {
                    sqlx::query("UPDATE agent_runs SET correlation_id=? WHERE id != ?")
                        .bind(Uuid::new_v4())
                        .bind(f.request.agent_run_id)
                        .execute(&f.pool)
                        .await
                        .unwrap();
                }
                "session" => {
                    let path: String = sqlx::query_scalar("SELECT manifest_relative_path FROM native_audit_streams WHERE run_attempt_id=?")
                        .bind(first_attempt).fetch_one(&f.pool).await.unwrap();
                    let mut manifest: Value =
                        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                    manifest["session_id"] = json!(Uuid::new_v4());
                    std::fs::write(path, serde_json::to_vec(&manifest).unwrap()).unwrap();
                }
                "overlap" => {
                    sqlx::query("UPDATE agent_process_registry SET observed_exited_at=? WHERE run_attempt_id=?")
                        .bind(chrono::Utc::now()+chrono::Duration::minutes(1)).bind(first_attempt).execute(&f.pool).await.unwrap();
                }
                "workspace" => {
                    sqlx::query("UPDATE agent_runs SET workspace_path='/unknown' WHERE id=?")
                        .bind(f.request.agent_run_id)
                        .execute(&f.pool)
                        .await
                        .unwrap();
                }
                _ => {}
            }
            let mut latest = AgentRunRecord::find(&f.pool, f.request.agent_run_id)
                .await
                .unwrap()
                .unwrap();
            if mutation == "foreign_workspace" {
                latest.workspace_id = Uuid::new_v4();
            }
            let result = conversation_completion_proof(
                &f.pool,
                &latest,
                owner,
                f.request.workspace.workspace_id,
                f.temp.path(),
            )
            .await;
            assert_eq!(
                result.is_ok(),
                matches!(mutation, "valid" | "cancelled" | "failed"),
                "{mutation}: {result:?}"
            );
        }
    }

    #[tokio::test]
    async fn initialization_requires_completion_and_accepts_self_correction() {
        let mut fixture = Fixture::new().await;
        fixture
            .attempt(Some(
                fixture.operations(&["init", "update", "update"], true),
            ))
            .await;
        fixture.proof(CompletionPolicy::Initialize).await.unwrap();
        let mut fixture = Fixture::new().await;
        fixture.attempt(Some(vec![])).await;
        assert!(fixture.proof(CompletionPolicy::Initialize).await.is_err());
    }

    #[tokio::test]
    async fn released_reservation_excludes_a_writer_but_never_supplies_proof() -> anyhow::Result<()>
    {
        use services::services::{integration_admission::verify_wiki_order, workspace_lifecycle};

        let mut f = Fixture::new().await;
        f.attempt(None).await;
        let session = Some(f.request.session_id);
        let run = AgentRunRecord::find(&f.pool, f.request.agent_run_id)
            .await?
            .unwrap();
        sqlx::query(
            "UPDATE agent_process_registry SET registry_status='released',launch_requested=0,
            host_endpoint='fixture',host_token='fixture',host_instance_id='fixture',host_pid=12,
            pid=NULL,process_started_at=NULL,observed_exited_at=NULL",
        )
        .execute(&f.pool)
        .await?;
        assert!(ensure_writers_settled(&f.pool, &run).await.is_err());
        assert!(verify_wiki_order(&f.pool, session, None).await.is_err());

        sqlx::raw_sql("UPDATE agent_runs SET status='crashed'; UPDATE agent_run_attempts SET status='crashed';")
            .execute(&f.pool).await?;
        let run = AgentRunRecord::find(&f.pool, run.id).await?.unwrap();
        ensure_writers_settled(&f.pool, &run).await?;
        assert!(
            !workspace_lifecycle::has_active_writers(
                &mut *f.pool.acquire().await?,
                run.workspace_id
            )
            .await?
        );
        verify_wiki_order(&f.pool, session, None).await?;
        let preparation = json!({"prepared_at":chrono::Utc::now()});
        assert!(
            verify_wiki_order(&f.pool, session, Some(&preparation))
                .await
                .is_err()
        );
        assert!(f.proof(CompletionPolicy::Initialize).await.is_err());

        f.attempt(Some(f.operations(&["init"], true))).await;
        verify_wiki_order(&f.pool, session, Some(&preparation)).await?;
        f.proof(CompletionPolicy::Initialize).await?;
        Ok(())
    }

    #[tokio::test]
    async fn initialization_checks_all_attempts_not_latest_audit() {
        for earlier in [
            "empty",
            "missing",
            "unfinished",
            "bad_identity",
            "still_running",
            "missing_process",
            "unspawned",
            "not_started",
            "overlap",
            "corrupt",
        ] {
            let mut f = Fixture::new().await;
            let frames = match earlier {
                "missing" | "not_started" => None,
                "unfinished" => Some(f.operations(&["init"], false)),
                _ => Some(vec![]),
            };
            f.attempt(frames).await;
            f.attempt(Some(f.operations(&["init"], true))).await;
            let first = f.attempts[0].run_attempt_id;
            match earlier {
                "bad_identity" => {
                    let path: String = sqlx::query_scalar("SELECT manifest_relative_path FROM native_audit_streams WHERE run_attempt_id = ?")
                        .bind(first).fetch_one(&f.pool).await.unwrap();
                    let mut manifest: Value =
                        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                    manifest["session_id"] = json!(Uuid::new_v4());
                    std::fs::write(path, serde_json::to_vec(&manifest).unwrap()).unwrap();
                }
                "still_running" => {
                    sqlx::query("UPDATE agent_process_registry SET registry_status = 'unreachable', observed_exited_at = NULL WHERE run_attempt_id = ?")
                        .bind(first).execute(&f.pool).await.unwrap();
                }
                "missing_process" => {
                    sqlx::query("DELETE FROM agent_process_registry WHERE run_attempt_id = ?")
                        .bind(first)
                        .execute(&f.pool)
                        .await
                        .unwrap();
                }
                "unspawned" => {
                    sqlx::query("UPDATE agent_process_registry SET registry_status = 'reserved', pid = NULL, host_pid = NULL, host_endpoint = NULL, host_token = NULL, process_started_at = NULL, observed_exited_at = NULL, exit_code = NULL WHERE run_attempt_id = ?")
                        .bind(first).execute(&f.pool).await.unwrap();
                    let run = AgentRunRecord::find(&f.pool, f.request.agent_run_id)
                        .await
                        .unwrap()
                        .unwrap();
                    // Safe to clean up, insufficient to publish Wiki.
                    ensure_writers_settled(&f.pool, &run).await.unwrap();
                }
                "not_started" => {
                    sqlx::query("UPDATE agent_run_attempts SET status='cancelled' WHERE id=?")
                        .bind(first)
                        .execute(&f.pool)
                        .await
                        .unwrap();
                    sqlx::query("UPDATE agent_process_registry SET registry_status='not_started',pid=NULL,process_started_at=NULL,observed_exited_at=NULL,exit_code=NULL WHERE run_attempt_id=?")
                        .bind(first).execute(&f.pool).await.unwrap();
                    let run = AgentRunRecord::find(&f.pool, f.request.agent_run_id)
                        .await
                        .unwrap()
                        .unwrap();
                    // Cleanup may proceed, but unstarted is never successful Wiki proof.
                    ensure_writers_settled(&f.pool, &run).await.unwrap();
                }
                "overlap" => {
                    sqlx::query("UPDATE agent_process_registry SET observed_exited_at = ? WHERE run_attempt_id = ?")
                        .bind(chrono::Utc::now() + chrono::Duration::seconds(10))
                        .bind(first).execute(&f.pool).await.unwrap();
                }
                "corrupt" => {
                    let path: String = sqlx::query_scalar("SELECT frames_relative_path FROM native_audit_streams WHERE run_attempt_id = ?")
                        .bind(first).fetch_one(&f.pool).await.unwrap();
                    std::fs::write(path, "corrupt\n").unwrap();
                }
                _ => {}
            }
            let result = f.proof(CompletionPolicy::Initialize).await;
            assert_eq!(result.is_ok(), earlier == "empty", "{earlier}: {result:?}");
        }
    }

    #[tokio::test]
    async fn sync_gate_checks_all_attempts_and_process_exit_before_cleanup() {
        for earlier in ["empty", "missing", "unfinished"] {
            let mut f = Fixture::new().await;
            f.attempt(match earlier {
                "missing" => None,
                "unfinished" => Some(f.operations(&["update"], false)),
                _ => Some(vec![]),
            })
            .await;
            f.attempt(Some(f.operations(&["update", "update"], true)))
                .await;
            let result = f.proof(CompletionPolicy::Sync).await;
            assert_eq!(result.is_ok(), earlier == "empty", "{earlier}: {result:?}");
        }
        let mut f = Fixture::new().await;
        f.attempt(Some(vec![])).await;
        assert!(f.proof(CompletionPolicy::Sync).await.is_err());
        let mut run = AgentRunRecord::find(&f.pool, f.request.agent_run_id)
            .await
            .unwrap()
            .unwrap();
        run.status = AgentRunStatus::Cancelled;
        ensure_writers_settled(&f.pool, &run).await.unwrap();
        sqlx::query("UPDATE agent_process_registry SET registry_status = 'running', observed_exited_at = NULL").execute(&f.pool).await.unwrap();
        assert!(
            ensure_writers_settled(&f.pool, &run)
                .await
                .unwrap_err()
                .downcast_ref::<MaintenanceFenced>()
                .is_some()
        );
    }
    #[tokio::test]
    async fn conversation_retrieval_overlap_never_hides_an_unfinished_writer() {
        for finished in [false, true] {
            let mut f = Fixture::new().await;
            let calls = f.operations(&["update"], finished);
            let id = Uuid::new_v4();
            let read = |method| {
                json!({"method":method,"params":{"threadId":"root","item":{
                    "id":id,"type":"mcpToolCall","server":"openwiki","tool":"openwiki_search",
                    "arguments":{"root":f.temp.path(),"query":"contract"},
                    "result":{"structuredContent":{"results":[]}},"error":null,"status":"completed"
                }}})
            };
            let mut frames = vec![
                read("item/started"),
                calls[0].clone(),
                read("item/completed"),
            ];
            frames.extend_from_slice(&calls[1..]);
            f.attempt(Some(frames)).await;
            let run = AgentRunRecord::find(&f.pool, f.request.agent_run_id)
                .await
                .unwrap()
                .unwrap();
            let result = conversation_completion_proof(
                &f.pool,
                &run,
                f.request.correlation_id,
                f.request.workspace.workspace_id,
                f.temp.path(),
            )
            .await;
            assert_eq!(result.is_ok(), finished, "{result:?}");
        }
    }
}
