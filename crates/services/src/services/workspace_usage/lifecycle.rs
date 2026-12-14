//! Execution ownership is a temporary reservation, not a separate class of workspace.
use executors::runtime::{AgentGoalStatus, AgentRunPortCommand, AgentRunStatus};

use super::*;

/// Verify the live writer before forwarding an instruction or resuming its existing Goal.
pub async fn allows_wiki_control(
    pool: &SqlitePool,
    workspace: &Workspace,
    request: &AgentRunRequestEnvelope,
    command: &AgentRunPortCommand,
) -> anyhow::Result<bool> {
    let goal_required = match command {
        AgentRunPortCommand::Steer { .. } => false,
        AgentRunPortCommand::GoalUpdate {
            objective: None,
            status: Some(AgentGoalStatus::Active),
            token_budget: None,
        } => true,
        _ => return Ok(false),
    };
    if !workspace.is_execution_only()
        || !workspace
            .execution_owner
            .as_ref()
            .is_some_and(|owner| owner.kind == OPENWIKI_SYNC)
    {
        return Ok(false);
    }
    let status: Option<AgentRunStatus> = sqlx::query_scalar(
        "SELECT status FROM agent_runs WHERE id=? AND workspace_id=? AND session_id=?
         AND (NOT ? OR execution_mode='goal')",
    )
    .bind(request.agent_run_id)
    .bind(workspace.id)
    .bind(request.session_id)
    .bind(goal_required)
    .fetch_optional(pool)
    .await?;
    if !status.is_some_and(|s| !s.is_terminal() && s != AgentRunStatus::Cancelling) {
        return Ok(false);
    }
    Ok(validate_agent_owner(pool, workspace, request, true)
        .await
        .is_ok())
}

/// Create a normal Board card when repository membership identifies one Board.
/// Never choose arbitrarily between projects or replace a user's existing link.
pub async fn ensure_wiki_board_link(
    pool: &SqlitePool,
    workspace: &Workspace,
) -> anyhow::Result<()> {
    ensure_link(pool, workspace, None, false).await
}

/// The caller must validate an explicit Project against the repository's current
/// associations. Without one, retain historical unambiguous-Board inference.
pub async fn ensure_wiki_board_link_for_project(
    pool: &SqlitePool,
    workspace: &Workspace,
    project_id: Option<Uuid>,
) -> anyhow::Result<()> {
    ensure_link(pool, workspace, project_id, true).await
}

async fn ensure_link(
    pool: &SqlitePool,
    workspace: &Workspace,
    project_id: Option<Uuid>,
    creating: bool,
) -> anyhow::Result<()> {
    let Some(owner) = workspace
        .execution_owner
        .as_ref()
        .filter(|owner| owner.kind == OPENWIKI_SYNC)
    else {
        return Ok(());
    };
    let Some(repo_id) = owner.repository_id else {
        return Ok(());
    };
    let linked: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM local_workspace_links WHERE workspace_id=?)",
    )
    .bind(workspace.id)
    .fetch_one(pool)
    .await?;
    if linked {
        return Ok(());
    }
    // Serialize the membership check and issue-number allocation without
    // generating a spurious Workspace update on every monitor tick.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let linked: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM local_workspace_links WHERE workspace_id=?)",
    )
    .bind(workspace.id)
    .fetch_one(&mut *tx)
    .await?;
    if linked {
        return Ok(());
    }
    let projects: Vec<Uuid> = if let Some(project_id) = project_id {
        vec![project_id]
    } else {
        sqlx::query_scalar(
            "SELECT project_id FROM project_repos WHERE repo_id=?
         UNION SELECT i.project_id FROM workspace_repos wr
         JOIN local_workspace_links l ON l.workspace_id=wr.workspace_id
         JOIN local_issues i ON i.id=l.issue_id
         WHERE wr.repo_id=? ORDER BY project_id",
        )
        .bind(repo_id)
        .bind(repo_id)
        .fetch_all(&mut *tx)
        .await?
    };
    let [project_id] = projects.as_slice() else {
        return Ok(());
    };
    let status: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM local_project_statuses WHERE project_id=? AND kind='ready'",
    )
    .bind(project_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(status) = status else {
        return Ok(());
    };
    let (number, simple_id) =
        db::models::issue_number::next_issue_number(&mut tx, *project_id).await?;
    let issue_id = Uuid::new_v4();
    sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,description,sort_order) VALUES(?,?,?,?,?,?,?,0)")
        .bind(issue_id).bind(project_id).bind(number).bind(simple_id)
        .bind(status).bind(workspace.name.as_deref().unwrap_or("OpenWiki"))
        .bind("OpenWiki repository maintenance. Execution history and operator instructions are available in the linked workspace.")
        .execute(&mut *tx).await?;
    db::issue_search::sync(&mut tx, issue_id).await?;
    sqlx::query(
        "INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)",
    )
    .bind(workspace.id)
    .bind(project_id)
    .bind(issue_id)
    .execute(&mut *tx)
    .await?;
    // Startup backfill can create links for historical bound owners. Only a
    // newly prepared, unbound Wiki owner opts into completion cleanup.
    if owner.run_id.is_none() {
        sqlx::query("INSERT INTO generated_issue_workspaces(workspace_id,issue_id,project_id,owner_kind,repository_id,owner_run_id) VALUES(?,?,?,?,?,?)")
        .bind(workspace.id).bind(issue_id).bind(project_id).bind(&owner.kind).bind(repo_id).bind(owner.run_id.map(|id| id.to_string()))
        .execute(&mut *tx).await?;
    }
    db::models::board_tag::attach_system(&mut tx, *project_id, issue_id).await?;
    use db::domain_events::Detail;
    // Backfill of a historical owner is not a new Workspace.
    let details =
        std::iter::once(Detail::IssueCreated).chain(creating.then_some(Detail::WorkspaceCreated {
            workspace_id: workspace.id,
        }));
    let events = db::domain_events::for_issue(pool, &mut tx, issue_id, details).await;
    db::issue_search::commit(tx, pool).await?;
    db::domain_events::publish(pool, events).await;
    Ok(())
}

/// Release completed reservations only after all processes and product cleanup
/// have settled. Keep historical ownership/results for inspection and attribution.
pub async fn release_completed(pool: &SqlitePool) -> anyhow::Result<Vec<Workspace>> {
    release_execution_workspaces(pool, None).await
}

pub async fn release_completed_workspace(
    pool: &SqlitePool,
    id: Uuid,
) -> anyhow::Result<Option<Workspace>> {
    Ok(release_execution_workspaces(pool, Some(id)).await?.pop())
}

async fn release_execution_workspaces(
    pool: &SqlitePool,
    id: Option<Uuid>,
) -> anyhow::Result<Vec<Workspace>> {
    let mut released = Vec::new();
    // Compare the persisted JSON bytes, not a re-serialized struct: older
    // records may omit optional fields or use a different property order.
    let rows: Vec<(Uuid, String)> = if let Some(id) = id {
        sqlx::query_as("SELECT id,execution_owner FROM workspaces WHERE id=? AND usage='execution_only' AND execution_owner IS NOT NULL")
            .bind(id).fetch_all(pool).await?
    } else {
        sqlx::query_as("SELECT id,execution_owner FROM workspaces WHERE usage='execution_only' AND execution_owner IS NOT NULL")
            .fetch_all(pool).await?
    };
    for (id, expected_owner) in rows {
        let Some(workspace) = Workspace::find_by_id(pool, id).await? else {
            continue;
        };
        let idle = match cleanup_allowed(pool, id).await {
            Ok(idle) => idle,
            Err(error) => {
                tracing::warn!(workspace_id=%id, %error, "Workspace reservation retained");
                continue;
            }
        };
        if !idle {
            continue;
        }
        if let Some(owner) = &workspace.execution_owner
            && owner.kind == INTEGRATION
            && let Some(run_id) = owner.run_id
        {
            let run = db::models::integration::IntegrationRun::find(pool, run_id).await?;
            if !matches!(run.status.as_str(), "succeeded" | "failed" | "cancelled")
                || db::models::integration::workspace_owner(pool, id)
                    .await?
                    .is_some()
            {
                continue;
            }
        }
        let mut tx = pool.begin().await?;
        let changed = sqlx::query("UPDATE workspaces SET usage='interactive',updated_at=datetime('now','subsec') WHERE id=? AND usage='execution_only' AND execution_owner=?")
            .bind(id).bind(expected_owner).execute(&mut *tx).await?;
        db::ui_changes::commit(tx, pool, db::ui_changes::UiChange::Workspaces).await?;
        if changed.rows_affected() == 1 {
            released.push(workspace);
        }
    }
    Ok(released)
}
