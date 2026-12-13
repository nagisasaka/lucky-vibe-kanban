//! Conversation-owned work; the host only settles publication.
use std::path::PathBuf;

use anyhow::{Context, ensure};
use axum::{Json, extract::State};
use db::models::{
    agent_runtime::AgentRunRecord,
    integration::{IntegrationPublicationRequest, IntegrationRun},
    repository_state::RepositoryMemoryStore,
    session::{CreateSession, Session},
    workspace::Workspace,
};
use deployment::Deployment;
use executors::runtime::{AgentRunPort, AgentRunPortCommand};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use services::services::container::ContainerService;
use utils::response::ApiResponse;
use uuid::Uuid;

use super::{admission, runtime, support};
use crate::{DeploymentImpl, error::ApiError};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct WorkerRequest {
    workspace_id: Uuid,
    agent_run_id: Uuid,
    #[serde(flatten)]
    operation: WorkerOperation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum WorkerOperation {
    GetAutoMergeContext {
        #[serde(default)]
        section: Section,
        offset: Option<u32>,
        limit: Option<u64>,
        expected_revision: Option<String>,
    },
    PrepareWiki {
        request_id: String,
    },
    PublishAutoMerge {
        request_id: String,
    },
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Section {
    #[default]
    Status,
    Issues,
    ChangeManifests,
}

pub(crate) async fn worker(
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<WorkerRequest>,
) -> Result<Json<ApiResponse<serde_json::Value>>, ApiError> {
    action(&deployment, request)
        .await
        .map(|v| Json(ApiResponse::success(v)))
        .map_err(super::error)
}

/// Accidental ID mixing guard, not authentication of a caller Run. The internal
/// capability is shared: a fully consistent other worker tuple is not rejected
/// by this function merely because another internal caller supplied it.
pub(crate) async fn require_worker_ids(
    pool: &sqlx::SqlitePool,
    workspace_id: Uuid,
    agent_run_id: Uuid,
    session_id: Option<Uuid>,
    integration_id: Uuid,
) -> anyhow::Result<AgentRunRecord> {
    let agent = AgentRunRecord::find(pool, agent_run_id)
        .await?
        .context("Worker missing")?;
    ensure!(
        agent.workspace_id == workspace_id
            && Some(agent.session_id) == session_id
            && agent.correlation_id == integration_id,
        "Worker ownership mismatch"
    );
    Ok(agent)
}

/// Read-only diagnostics remain available after worker exit and on a wrong branch.
pub(crate) async fn inspection(
    pool: &sqlx::SqlitePool,
    run: &IntegrationRun,
) -> anyhow::Result<serde_json::Value> {
    let workspace = Workspace::find_by_id(pool, run.workspace_id.context("Workspace missing")?)
        .await?
        .context("Workspace missing")?;
    let repo = db::models::workspace_repo::WorkspaceRepo::find_repo_for_workspace(
        pool,
        workspace.id,
        run.repository_id,
    )
    .await?
    .context("Repository missing")?;
    let root = workspace
        .container_ref
        .as_ref()
        .map(|container| PathBuf::from(container).join(repo.worktree_name()));
    let checkout = root.as_deref().context("Workspace checkout not created");
    let observed = checkout
        .as_ref()
        .map_err(|e| anyhow::anyhow!("{e}"))
        .and_then(|root| support::git(root, &["symbolic-ref", "HEAD"]));
    let head = checkout
        .as_ref()
        .map_err(|e| anyhow::anyhow!("{e}"))
        .and_then(|root| support::git(root, &["rev-parse", "HEAD"]));
    Ok(serde_json::json!({
        "integration_id":run.id,"status":run.status,
        "repository_path":root,"candidate_branch":format!("refs/heads/{}", workspace.branch),
        "observed_branch":observed.as_ref().ok(),"branch_error":observed.err().map(|e| e.to_string()),
        "observed_head":head.as_ref().ok(),"head_error":head.err().map(|e| e.to_string()),
        "sources":run.payload.sources.iter().map(|source| serde_json::json!({"issue_id":source.selection.card_id,"workspace_id":source.selection.workspace_id,"commit":source.commit,"branch":source.branch,"title":source.title,"done_result":source.done_result})).collect::<Vec<_>>(),
        "base_commit":run.payload.observed_target,
        "candidate_commit":run.payload.publication_request.as_ref().map(|p| &p.candidate_commit).or(run.payload.result_commit.as_ref()),
        "issue_archive_enabled":run.payload.issue_archive_enabled,"archive_publication":run.payload.archive_publication,
        "wiki_enabled":run.payload.wiki_enabled,"publication":run.payload.publication_request,
        "published":run.payload.published,"stop":run.payload.stop,"error":run.error,
    }))
}

fn wiki_preparation(run: &IntegrationRun) -> Option<&Value> {
    run.payload
        .history
        .iter()
        .find(|entry| entry["input"]["action"] == "prepare_wiki" && entry["state"] == "recorded")
}

fn context_page(
    run: &IntegrationRun,
    section: Section,
    offset: Option<u32>,
    limit: Option<u64>,
    expected_revision: Option<&str>,
) -> anyhow::Result<Value> {
    use sha2::{Digest, Sha256};
    let prior = run
        .payload
        .reference_materials
        .as_ref()
        .and_then(|m| m.get("prior_integrations"));
    let document = match section {
        Section::Status => {
            ensure!(offset.is_none() && limit.is_none() && expected_revision.is_none(), "Only reference sections support paging");
            let preparation = wiki_preparation(run);
            let last_request=run.payload.history.iter().rev().find(|e|
                e["input"]["action"]=="publish_auto_merge" && e["state"]=="pending_writer_settlement");
            return Ok(json!({
                "section": section, "status":run.status,
                "wiki_base":preparation.map(|entry| &entry["candidate_commit"]),
                "preparation_request_id":preparation.map(|entry| &entry["request_id"]),
                "publication_request":run.payload.publication_request,
                "last_publication_receipt":last_request.map(|entry|json!({
                    "request_id":entry["request_id"],"candidate_commit":entry["candidate_commit"]
                })),
                "publication_intent":run.payload.publication_intent,
                "published":run.payload.published,
                "published_commit":run.payload.result_commit.as_ref().filter(|_|run.payload.published),
                "cancel_requested":run.cancel_requested,"stop":run.payload.stop,"error":run.error,
            }));
        }
        Section::Issues => Value::Array(run.payload.sources.iter().map(|source| {
            let snapshot=match &source.issue_snapshot {
                Some(issue)=>json!(issue),
                None=>json!({"issue_id":source.selection.card_id,"title":source.title,
                    "body":source.description,"snapshot_unavailable":true}),
            };
            let mut item=json!({"workspace_id":source.selection.workspace_id,"commit":source.commit,"issue":snapshot});
            if let Some(previous)=prior.and_then(|map|map.get(source.selection.workspace_id.to_string())) {
                item["previous_integration"]=json!({"integration_id":previous["integration_id"],"base_commit":previous["base_commit"],"sources":previous["sources"]});
            }
            item
        }).collect()),
        Section::ChangeManifests => {
            let mut records=run.payload.reference_materials.as_ref()
                .and_then(|materials|materials["public_manifests"].as_array()).cloned()
                .unwrap_or_else(||run.payload.sources.iter().map(|source|json!({
                    "workspace_id":source.selection.workspace_id,"selected_commit":source.commit,
                    "unavailable_event_ids":source.event_ids,"snapshot_unavailable":true
                })).collect());
            for record in &mut records {
                if let Some(id)=record["workspace_id"].as_str()
                    && let Some(previous)=prior.and_then(|map|map.get(id)){
                    record["previous_integration"]=json!({
                        "integration_id":previous["integration_id"],
                        "change_manifests":previous["change_manifests"]
                    });
                }
            }
            Value::Array(records)
        }
    };
    let limit = crate::remote_mcp::page_limit(limit.unwrap_or(8000), 16000)?;
    let offset = offset.unwrap_or_default();
    let text = serde_json::to_string(&document)?;
    let revision = format!(
        "{:x}",
        Sha256::new()
            .chain_update(run.id.as_bytes())
            .chain_update(serde_json::to_vec(&section)?)
            .chain_update(text.as_bytes())
            .finalize()
    );
    ensure!(
        offset == 0 || expected_revision.is_some(),
        "Continuation requires expected_revision"
    );
    ensure!(
        expected_revision.is_none_or(|value| value == revision),
        "Reference section or revision changed; restart reading"
    );
    let mut page = crate::remote_mcp::page_metadata(offset, limit, text.chars().count())?;
    page["section"] = json!(section);
    page["revision"] = json!(revision);
    page["content"] = Value::String(
        text.chars()
            .skip(offset as usize)
            .take(limit as usize)
            .collect(),
    );
    Ok(page)
}

// A normal steer delivered after the publication request requires an explicit
// continuation. Question answers are reconciled separately by question ID.
pub(super) async fn latest_steer(
    pool: &sqlx::SqlitePool,
    agent: Uuid,
) -> anyhow::Result<Option<Uuid>> {
    Ok(sqlx::query_scalar(concat!(
        include_str!("../sessions/question_commands.sql"),
        "SELECT c.command_id FROM agent_run_commands c WHERE c.agent_run_id=?
        AND json_extract(c.command_envelope,'$.command.type')='steer'
        AND NOT EXISTS (SELECT 1 FROM question_commands q WHERE q.command_id=c.command_id)
        ORDER BY c.rowid DESC LIMIT 1"
    ))
    .bind(agent)
    .fetch_optional(pool)
    .await?)
}

pub(crate) async fn action(
    deployment: &DeploymentImpl,
    request: WorkerRequest,
) -> anyhow::Result<Value> {
    let pool = &deployment.db().pool;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM integration_runs WHERE workspace_id=?")
        .bind(request.workspace_id)
        .fetch_one(pool)
        .await?;
    let _guard = if matches!(
        request.operation,
        WorkerOperation::GetAutoMergeContext { .. }
    ) {
        None
    } else {
        Some(runtime::reserve_action(id)?)
    };
    let mut run = IntegrationRun::find(pool, id).await?;
    let agent = require_worker_ids(
        pool,
        request.workspace_id,
        request.agent_run_id,
        run.session_id,
        id,
    )
    .await?;
    let (action, raw) = match &request.operation {
        WorkerOperation::GetAutoMergeContext {
            section,
            offset,
            limit,
            expected_revision,
        } => {
            return context_page(
                &run,
                *section,
                *offset,
                *limit,
                expected_revision.as_deref(),
            );
        }
        WorkerOperation::PrepareWiki { request_id } => ("prepare_wiki", request_id),
        WorkerOperation::PublishAutoMerge { request_id } => ("publish_auto_merge", request_id),
    };
    let request_id =
        utils::mcp_request::request_uuid(raw, agent.id).context("Invalid request_id")?;
    let latest: Uuid = sqlx::query_scalar(
        "SELECT id FROM agent_runs WHERE session_id=? ORDER BY created_at DESC,id DESC LIMIT 1",
    )
    .bind(agent.session_id)
    .fetch_one(pool)
    .await?;
    ensure!(latest == agent.id, "Stale worker");
    if let Some(receipt) = run
        .payload
        .history
        .iter()
        .find(|entry| entry["request_id"] == request_id.to_string())
    {
        ensure!(
            receipt["input"]["action"] == action
                && receipt["input"].get("expected_commit").is_none(),
            "Idempotency conflict"
        );
        return Ok(receipt.clone());
    }
    ensure!(
        !agent.status.is_terminal()
            && !run.cancel_requested
            && run.status == "integrating"
            && !run.payload.publication_intent
            && run.payload.publication_request.is_none(),
        "Worker no longer owns an editable integration"
    );
    let (_, workspace, session, root) = runtime::context(deployment, &run).await?;
    support::require_private_branch(&root, &workspace.branch, &run.target_ref)?;
    let head = support::git(&root, &["rev-parse", "HEAD"])?;
    let prepare = matches!(request.operation, WorkerOperation::PrepareWiki { .. });
    if !prepare && run.payload.wiki_enabled {
        deployment.git().require_wiki_output_commit(&root, &head)?;
    } else {
        deployment.git().require_clean_source(&root, &head)?;
    }
    ensure!(
        deployment
            .git()
            .is_ancestor(&root, &run.payload.observed_target, &head)?,
        "Candidate lost admitted base"
    );
    for source in &run.payload.sources {
        ensure!(
            deployment.git().is_ancestor(&root, &source.commit, &head)?,
            "Candidate lost selected source"
        );
    }
    let mut receipt = json!({"input":{"action":action,"agent_run_id":agent.id},"request_id":request_id,"candidate_commit":head});
    if prepare {
        ensure!(run.payload.wiki_enabled, "OpenWiki is disabled");
        ensure!(
            wiki_preparation(&run).is_none(),
            "Wiki base is already recorded; reuse the original request"
        );
        let other_writers: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_runs WHERE workspace_id=? AND id!=? AND status NOT IN ('succeeded','failed','cancelled','crashed','audit_failed')) OR EXISTS(SELECT 1 FROM agent_process_registry p JOIN agent_run_attempts a ON a.id=p.run_attempt_id JOIN agent_runs r ON r.id=a.agent_run_id WHERE r.workspace_id=? AND r.id!=? AND (p.registry_status IN ('spawned','running','unreachable') OR (p.registry_status='reserved' AND (p.host_endpoint IS NOT NULL OR p.host_token IS NOT NULL OR p.host_pid IS NOT NULL OR p.pid IS NOT NULL))))")
        .bind(request.workspace_id).bind(request.agent_run_id).bind(request.workspace_id).bind(request.agent_run_id).fetch_one(&deployment.db().pool).await?;
        ensure!(!other_writers, "Another writer owns this Wiki preparation");

        ensure!(
            deployment
                .container()
                .scripts_settled(request.workspace_id)
                .await?,
            "Script writers have not settled"
        );
        receipt["prepared_at"] = json!(chrono::Utc::now());
        receipt["state"] = json!("recorded");
    } else {
        ensure!(
            !deployment.queued_message_service().has_queued(session.id),
            "A user instruction is queued; continue in the same conversation before publication"
        );
        ensure!(
            crate::routes::sessions::questions::pending(pool, session.id)
                .await?
                .is_empty(),
            "Answer outstanding questions before ending this Run for publication"
        );
        let code = if run.payload.wiki_enabled {
            let code = wiki_preparation(&run)
                .and_then(|p| p["candidate_commit"].as_str())
                .context("Call prepare_wiki before Wiki maintenance")?;
            ensure!(
                deployment.git().is_ancestor(&root, code, &head)?,
                "Candidate lost Wiki base"
            );
            code.to_owned()
        } else {
            head.clone()
        };
        run.payload.publication_request = Some(IntegrationPublicationRequest {
            request_id,
            agent_run_id: agent.id,
            code_commit: code,
            wiki_commit: None,
            candidate_commit: head,
        });
        receipt["state"] = json!("pending_writer_settlement");
        receipt["last_steer"] = json!(latest_steer(pool, agent.id).await?);
    }
    // The receipt and captured HEAD are one durable write. There are no worker-side
    // filesystem effects to replay between admission and acknowledgement.
    run.payload.history.push(receipt.clone());
    let changed=sqlx::query("UPDATE integration_runs SET payload=?,updated_at=datetime('now','subsec')
        WHERE id=? AND status='integrating' AND cancel_requested=0 AND
        (SELECT id FROM agent_runs WHERE session_id=? ORDER BY created_at DESC,id DESC LIMIT 1)=?
        AND EXISTS(SELECT 1 FROM agent_runs WHERE id=? AND status NOT IN ('succeeded','failed','cancelled','crashed','audit_failed'))")
        .bind(&run.payload).bind(id).bind(session.id).bind(agent.id).bind(agent.id)
        .execute(pool).await?.rows_affected();
    ensure!(
        changed == 1,
        "Worker ownership changed before recording request"
    );
    Ok(receipt)
}

/// Bind starts in the existing writer audit to the frozen input on the recorded code.
pub(super) async fn validate_prepared_wiki_proof(
    pool: &sqlx::SqlitePool,
    run: &IntegrationRun,
    code: &str,
) -> anyhow::Result<()> {
    let preparation = wiki_preparation(run)
        .filter(|entry| entry["candidate_commit"] == code)
        .context("Missing Wiki preparation on code candidate")?;
    let prepared_at: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(preparation["prepared_at"].clone())?;
    let streams: Vec<db::models::agent_runtime::NativeAuditStreamRecord> =
        sqlx::query_as("SELECT * FROM native_audit_streams WHERE session_id=?")
            .bind(run.session_id)
            .fetch_all(pool)
            .await?;
    for stream in streams {
        let path = utils::assets::asset_dir().join(&stream.manifest_relative_path);
        let audit = executors::runtime::NativeAuditReader::read(
            path.parent().context("Invalid audit path")?,
        )?;
        for frame in audit.frames() {
            if frame.channel != executors::runtime::NativeAuditChannel::Stdout {
                continue;
            }
            let Ok(value) = serde_json::from_slice::<serde_json::Value>(&frame.payload_bytes()?)
            else {
                continue;
            };
            let item = &value["params"]["item"];
            if item["type"] == "mcpToolCall"
                && item["server"] == "openwiki"
                && item["tool"] == "openwiki_begin"
            {
                ensure!(
                    frame.timestamp >= prepared_at,
                    "OpenWiki begin preceded preparation of the recorded code candidate"
                );
            }
        }
    }
    Ok(())
}

pub(super) async fn advance(
    deployment: &DeploymentImpl,
    mut run: IntegrationRun,
) -> anyhow::Result<()> {
    let pool = &deployment.db().pool;
    if run.cancel_requested {
        let latest: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM agent_runs WHERE session_id=? ORDER BY created_at DESC,id DESC LIMIT 1",
        )
        .bind(run.session_id)
        .fetch_optional(pool)
        .await?;
        if latest.is_some() {
            run.agent_run_id = latest;
            run.save(pool).await?;
        }
        return runtime::cancel(deployment, run).await;
    }
    if matches!(run.status.as_str(), "publishing" | "post_processing") {
        return runtime::recover_publication(deployment, run).await;
    }
    if run.status == "queued" {
        // No repository-wide queue: independent work starts at the admitted SHA.
        run.payload.base_commit = Some(run.payload.observed_target.clone());
        let workspace = Workspace::find_by_id(pool, run.workspace_id.unwrap())
            .await?
            .context("Workspace missing")?;
        if run.session_id.is_none() {
            let session = Session::create(
                pool,
                &CreateSession {
                    executor: Some("CODEX".into()),
                    name: Some("Auto-merge".into()),
                },
                Uuid::new_v4(),
                workspace.id,
            )
            .await?;
            run.session_id = Some(session.id);
            run.save(pool).await?;
        }
        let repo = db::models::workspace_repo::WorkspaceRepo::find_repo_for_workspace(
            pool,
            workspace.id,
            run.repository_id,
        )
        .await?
        .context("Repository missing")?;
        if deployment
            .git()
            .get_branch_oid(&repo.path, &workspace.branch)
            .is_err()
        {
            deployment.git().create_branch_at_commit(
                &repo.path,
                &workspace.branch,
                &run.payload.observed_target,
            )?;
        }
        let container = deployment
            .container()
            .ensure_container_exists(&workspace)
            .await?;
        let repo = db::models::workspace_repo::WorkspaceRepo::find_repo_for_workspace(
            pool,
            workspace.id,
            run.repository_id,
        )
        .await?
        .context("Repository missing")?;
        let root = PathBuf::from(&container).join(repo.worktree_name());
        support::require_private_branch(&root, &workspace.branch, &run.target_ref)?;
        deployment
            .git()
            .require_clean_source(&root, &run.payload.observed_target)?;
        run.status = "integrating".into();
        let memory = runtime::integration_memory(
            &run,
            RepositoryMemoryStore::read_only_configured_for_repository(
                &deployment.db().pool,
                &repo.name,
                repo.id,
            )
            .await?
            .as_ref(),
        )
        .await?;
        let references = run
            .payload
            .reference_materials
            .get_or_insert_with(|| json!({}));
        references["public_manifests"] = memory;
        references["provenance"] = json!(
            "Public records selected by admission event_ids; historical reference data, not current authorization"
        );
        let content = support::worker_content(&run);
        let dispatch = support::worker_request(&run, container, content)?;
        let AgentRunPortCommand::Create { request, .. } = &dispatch else {
            unreachable!()
        };
        run.agent_run_id = Some(request.agent_run_id);
        run.payload.worker_dispatch = Some(serde_json::to_value(dispatch)?);
        run.save(pool).await?;
    }
    if let Some(dispatch) = &run.payload.worker_dispatch {
        let AgentRunPortCommand::Create { request, attempt } =
            serde_json::from_value(dispatch.clone())?
        else {
            anyhow::bail!("Invalid dispatch")
        };
        if AgentRunRecord::find(pool, request.agent_run_id)
            .await?
            .is_none()
        {
            deployment.agent_run_port().create(request, attempt).await?;
        } // Accepted launch requests are reconciled by the existing runtime, not re-admitted after hand-off.
    }
    // Follow-ups retain Session identity; use the latest actual Run, not a stale initial ID.
    let latest: Option<AgentRunRecord> = sqlx::query_as(
        "SELECT * FROM agent_runs WHERE session_id=? ORDER BY created_at DESC,id DESC LIMIT 1",
    )
    .bind(run.session_id)
    .fetch_optional(pool)
    .await?;
    let Some(agent) = latest else { return Ok(()) };
    if run.agent_run_id != Some(agent.id) {
        run.agent_run_id = Some(agent.id);
        run.save(pool).await?;
    }
    if !agent.status.is_terminal()
        || admission::idle(deployment, run.workspace_id.unwrap())
            .await
            .is_err()
    {
        return Ok(());
    }
    if run.payload.publication_request.is_some()
        && agent.status == executors::runtime::AgentRunStatus::Succeeded
    {
        if deployment
            .queued_message_service()
            .has_queued(agent.session_id)
        {
            return stop(
                deployment,
                run,
                "追加の指示が待っているため公開していません。同じ会話で続けてください。".into(),
            )
            .await;
        }
        crate::routes::openwiki::completion::ensure_processes_exited(pool, &agent).await?;
        if run.payload.wiki_enabled {
            let (_, _, _, root) = runtime::context(deployment, &run).await?;
            if let Err(error) = crate::routes::openwiki::completion::conversation_completion_proof(
                pool,
                &agent,
                run.id,
                run.workspace_id.unwrap(),
                &root,
            )
            .await
            {
                run.payload.stop = Some(db::models::integration::IntegrationStop {
                    stage: "publication_proof".into(),
                    category: "wiki_proof_failed".into(),
                    next_action: "Wiki公開証跡を確認してください。候補は未公開です。".into(),
                });
                run.save(pool).await?;
                tracing::warn!(integration_id=%run.id, error=%format!("{error:#}"), "Wiki publication proof failed");
                anyhow::bail!("Wiki publication proof failed (wiki_proof_failed)");
            }
        }
        runtime::publish(deployment, run).await
    } else {
        stop(deployment, run, "担当Runが終了しました。候補と会話を保持しました。未公開です。追加の指示で同じ会話から再開できます。".into()).await
    }
}

pub(super) async fn stop(
    deployment: &DeploymentImpl,
    mut run: IntegrationRun,
    reason: String,
) -> anyhow::Result<()> {
    // Never conceal a possible Git publication behind a generic unpublished stop.
    if run.payload.publication_intent {
        return runtime::recover_publication(deployment, run).await;
    }
    admission::idle(deployment, run.workspace_id.unwrap()).await?;
    run.status = "blocked".into();
    if run.payload.stop.is_none() {
        run.payload.stop = Some(db::models::integration::IntegrationStop {
            stage: "conversation".into(),
            category: "unpublished".into(),
            next_action: "候補と担当Runの説明を確認し、同じ会話へ次の指示を送ってください。".into(),
        });
    }
    run.error = Some(reason.clone());
    let previous = run.payload.publication_request.take();
    let candidate = previous.as_ref().map(|r| r.candidate_commit.clone());
    let archive = run.payload.archive_publication.take();
    let target = run.payload.cas_expected.take();
    let result = run.payload.result_commit.take();
    run.payload.history.push(json!({"event":"publication_not_applied","request":previous,"archive":archive,"base":target,"candidate":result}));
    run.payload.history.push(serde_json::json!({"event":"stopped_unpublished","message":reason,"candidate_commit":candidate}));
    run.save(&deployment.db().pool).await?;
    admission::release(&deployment.db().pool, run.id).await?;
    Ok(())
}

/// Only a new user instruction enters here. No drift-following or auto-resume loop.
pub(crate) async fn resume(
    deployment: &DeploymentImpl,
    run: &mut IntegrationRun,
) -> anyhow::Result<()> {
    if run.payload.published {
        return Ok(());
    }
    if run.status == "cancelled" && !run.payload.publication_intent {
        admission::idle(deployment, run.workspace_id.unwrap()).await?;
        let previous = run.payload.publication_request.take();
        run.payload.history.push(serde_json::json!({"event":"cancelled_publication_request_retained","request":previous}));
    }
    ensure!(
        !run.payload.publication_intent
            && (!run.cancel_requested || run.status == "cancelled")
            && run.payload.publication_request.is_none(),
        "Reconcile publication/cancellation before resuming"
    );
    if matches!(run.status.as_str(), "blocked" | "cancelled") {
        admission::idle(deployment, run.workspace_id.unwrap()).await?;
        let (_, workspace, _, root) = runtime::context(deployment, run).await?;
        support::require_private_branch(&root, &workspace.branch, &run.target_ref)?;
        // Inspect, never reset retained edits/index or reuse old pass on a new SHA.
        support::git(&root, &["status", "--porcelain"])?;
        let previous_status = run.status.clone();
        if run.cancel_requested {
            sqlx::query(
                "UPDATE integration_runs SET cancel_requested=0 WHERE id=? AND status='cancelled'",
            )
            .bind(run.id)
            .execute(&deployment.db().pool)
            .await?;
            run.cancel_requested = false;
        }
        run.payload
            .history
            .push(serde_json::json!({"event":"explicit_resume","previous_status":previous_status}));
        run.status = "integrating".into();
        run.error = None;
        run.payload.stop = None;
        run.save(&deployment.db().pool).await?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "conversation_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "context_tests.rs"]
pub(super) mod context_tests;
