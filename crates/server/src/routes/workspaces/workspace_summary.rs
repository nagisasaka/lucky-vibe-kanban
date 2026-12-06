use std::collections::HashMap;

use axum::{Json, extract::State, response::Json as ResponseJson};
use db::models::{
    agent_runtime::{AgentRunRecord, AgentRunWorkspaceSummaryRecord},
    execution_process::ExecutionProcess,
    merge::MergeStatus,
    pull_request::PullRequest,
    workspace::Workspace,
    workspace_diff_stats::WorkspaceDiffStats,
};
use deployment::Deployment;
use executors::runtime::AgentRunStatus;
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{DeploymentImpl, error::ApiError};

/// Request for fetching workspace summaries
#[derive(Debug, Deserialize, Serialize, TS)]
pub struct WorkspaceSummaryRequest {
    pub archived: bool,
}

/// Summary info for a single workspace
#[derive(Debug, Serialize, TS)]
pub struct WorkspaceSummary {
    pub workspace_id: Uuid,
    #[ts(type = "number | null")]
    pub files_changed: Option<i64>,
    #[ts(type = "number | null")]
    pub lines_added: Option<i64>,
    #[ts(type = "number | null")]
    pub lines_removed: Option<i64>,
    /// Session ID of the latest canonical AgentRun
    pub latest_session_id: Option<Uuid>,
    /// Whether a run approval or Integration intervention is pending.
    pub has_pending_approval: bool,
    /// Whether a current run has an actionable unresolved tool approval.
    pub has_pending_run_approval: bool,
    /// Whether a current run is waiting for input.
    pub has_pending_input: bool,
    /// Whether a current run's Goal is interrupted.
    pub has_blocked_goal: bool,
    /// Creation time of the latest canonical AgentRun (including waits and retries).
    #[ts(optional)]
    pub latest_process_started_at: Option<chrono::DateTime<chrono::Utc>>,
    /// When the latest canonical AgentRun reached its current terminal state
    #[ts(optional)]
    pub latest_process_completed_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Status of the latest canonical AgentRun
    pub latest_process_status: Option<AgentRunStatus>,
    /// Is a dev server currently running?
    pub has_running_dev_server: bool,
    /// Does this workspace have unseen canonical AgentRuns?
    pub has_unseen_turns: bool,
    /// PR status for this workspace (if any PR exists)
    pub pr_status: Option<MergeStatus>,
    /// PR number for this workspace (if any PR exists)
    pub pr_number: Option<i64>,
    /// PR URL for this workspace (if any PR exists)
    pub pr_url: Option<String>,
    // Any active canonical AgentRun or lifecycle script, not just the latest run.
    pub is_running: bool,
}

/// Response containing summaries for requested workspaces
#[derive(Debug, Serialize, TS)]
pub struct WorkspaceSummaryResponse {
    pub summaries: Vec<WorkspaceSummary>,
}

#[axum::debug_handler]
pub async fn get_workspace_summaries(
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<WorkspaceSummaryRequest>,
) -> Result<ResponseJson<ApiResponse<WorkspaceSummaryResponse>>, ApiError> {
    let summaries = workspace_summaries(&deployment.db().pool, request.archived).await?;
    Ok(ResponseJson(ApiResponse::success(
        WorkspaceSummaryResponse { summaries },
    )))
}

async fn workspace_summaries(
    pool: &sqlx::SqlitePool,
    archived: bool,
) -> Result<Vec<WorkspaceSummary>, sqlx::Error> {
    // 1. Fetch all workspaces with the given archived status
    let workspace_statuses = Workspace::find_all_with_status(pool, Some(archived), None).await?;
    // The legacy workspace patch stream does not observe AgentRun transitions.
    // Reuse this already-fetched aggregate in the polling summary so a terminal
    // maintenance/coding run cannot leave the sidebar permanently "running".
    let mut running_workspaces: std::collections::HashSet<_> = workspace_statuses
        .iter()
        .filter(|ws| ws.is_running)
        .map(|ws| ws.workspace.id)
        .collect();
    let workspaces: Vec<Workspace> = workspace_statuses
        .into_iter()
        .map(|ws| ws.workspace)
        .collect();

    if workspaces.is_empty() {
        return Ok(vec![]);
    }

    // 2. Fetch canonical AgentRun state for workspaces with this archived status
    let latest_agent_runs: HashMap<Uuid, AgentRunWorkspaceSummaryRecord> =
        AgentRunRecord::find_latest_for_workspaces(pool, archived)
            .await?
            .into_iter()
            .map(|summary| (summary.workspace_id, summary))
            .collect();

    // 3. Check which workspaces have running dev servers
    let dev_server_workspaces =
        ExecutionProcess::find_workspaces_with_running_dev_servers(pool, archived).await?;

    // 4. Check canonical waiting states rather than the legacy approval bridge
    let pending_run_approval_workspaces: std::collections::HashSet<_> =
        AgentRunRecord::find_workspaces_awaiting_approval(pool, archived)
            .await?
            .into_iter()
            .collect();
    let workspace_waits: HashMap<_, _> = AgentRunRecord::find_workspace_waits(pool, archived)
        .await?
        .into_iter()
        .map(|(workspace, input, goal)| (workspace, (input, goal)))
        .collect();

    let mut pending_approval_workspaces = pending_run_approval_workspaces.clone();
    let integrations: Vec<(Uuid, String)> = sqlx::query_as("SELECT workspace_id,status FROM integration_runs WHERE workspace_id IS NOT NULL AND status NOT IN ('succeeded','failed','cancelled')")
        .fetch_all(pool).await?;
    for (workspace, status) in integrations {
        if matches!(status.as_str(), "blocked" | "recovery_required") {
            pending_approval_workspaces.insert(workspace);
        } else {
            running_workspaces.insert(workspace);
        }
    }

    // 5. Check which workspaces have AgentRuns not acknowledged by the local UI
    let unseen_workspaces: std::collections::HashSet<_> =
        AgentRunRecord::find_workspaces_with_unseen(pool, archived)
            .await?
            .into_iter()
            .collect();

    // 6. Get PR status for each workspace
    let pr_statuses = PullRequest::get_latest_for_workspaces(pool, archived).await?;

    let diff_stats = WorkspaceDiffStats::for_archived_status(pool, archived).await?;

    Ok(workspaces
        .iter()
        .map(|ws| {
            let id = ws.id;
            let latest = latest_agent_runs.get(&id);
            let stats = diff_stats.get(&id);

            WorkspaceSummary {
                workspace_id: id,
                files_changed: stats.and_then(|stats| stats.files_changed),
                lines_added: stats.and_then(|stats| stats.lines_added),
                lines_removed: stats.and_then(|stats| stats.lines_removed),
                is_running: running_workspaces.contains(&id),
                latest_session_id: latest.map(|p| p.session_id),
                has_pending_approval: pending_approval_workspaces.contains(&id),
                has_pending_run_approval: pending_run_approval_workspaces.contains(&id),
                has_pending_input: workspace_waits.get(&id).is_some_and(|wait| wait.0),
                has_blocked_goal: workspace_waits.get(&id).is_some_and(|wait| wait.1),
                latest_process_started_at: latest.and_then(|p| p.started_at),
                latest_process_completed_at: latest
                    .filter(|p| p.status.is_terminal())
                    .and_then(|p| p.completed_at),
                latest_process_status: latest.map(|p| p.status),
                has_running_dev_server: dev_server_workspaces.contains(&id),
                has_unseen_turns: unseen_workspaces.contains(&id),
                pr_status: pr_statuses.get(&id).map(|pr| pr.pr_status.clone()),
                pr_number: pr_statuses.get(&id).map(|pr| pr.pr_number),
                pr_url: pr_statuses.get(&id).map(|pr| pr.pr_url.clone()),
            }
        })
        .collect())
}
