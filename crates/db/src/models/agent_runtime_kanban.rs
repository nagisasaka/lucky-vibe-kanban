use chrono::{DateTime, Utc};
use executors::runtime::{AgentEventEnvelope, AgentEventPayload, AgentRunStatus, ReducerApply};
use sqlx::FromRow;
use uuid::Uuid;

use super::ISSUE_REVIEW_ONLY_SQL;

/// Apply board effects alongside canonical event persistence, never on process exit
/// or projection rebuild. Status writes invalidate ownership, so replay and manual
/// edits cannot complete/reopen a card on behalf of an earlier run.
pub(super) async fn sync_kanban_lifecycle(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    event: &AgentEventEnvelope,
    previous: &(AgentRunStatus, Option<Uuid>),
    applied: ReducerApply,
) -> Result<(), sqlx::Error> {
    let AgentEventPayload::LifecycleChanged { status } = event.payload else {
        return Ok(());
    };
    let current_projection = applied == ReducerApply::Applied;
    let entering_wait = matches!(
        status,
        AgentRunStatus::AwaitingInput | AgentRunStatus::AwaitingApproval
    ) && status != previous.0;
    // After quarantine, any confirmed execution phase or terminal event can
    // reconcile Host Started. Evidence may have arrived after an earlier phase.
    let reconcile_start = applied == ReducerApply::AppliedDegraded
        && !matches!(status, AgentRunStatus::Pending | AgentRunStatus::Starting);
    if !(current_projection || reconcile_start) {
        return Ok(());
    }

    let new_attempt = previous.1 != Some(event.run_attempt_id);
    let before_running = new_attempt
        || matches!(
            previous.0,
            AgentRunStatus::Pending | AgentRunStatus::Starting
        );
    let mut starting = status == AgentRunStatus::Running && before_running;
    let was_cancelling = previous.0 == AgentRunStatus::Cancelling;
    if status == AgentRunStatus::Running && was_cancelling && !starting {
        // The cancellation request can project before the host's first Started.
        // Ordinary Running updates have their own timestamp and do not acquire.
        let started_at: Option<DateTime<Utc>> = sqlx::query_scalar(
            "SELECT process_started_at FROM agent_process_registry WHERE run_attempt_id = ?",
        )
        .bind(event.run_attempt_id)
        .fetch_one(&mut **tx)
        .await?;
        starting = started_at == Some(event.timestamp);
    }
    let terminal = status.is_terminal() && (new_attempt || !previous.0.is_terminal());
    let waiting_without_running = entering_wait && (before_running || was_cancelling);
    let terminal_without_running = terminal && (before_running || was_cancelling);
    let can_acquire =
        starting || waiting_without_running || terminal_without_running || reconcile_start;
    let moved = if can_acquire || terminal {
        sync_status(tx, event, status, can_acquire).await?
    } else {
        false
    };
    if moved || (current_projection && (starting || entering_wait || terminal)) {
        let issue_id: Option<Uuid> = sqlx::query_scalar(
            "SELECT l.issue_id FROM local_workspace_links l JOIN agent_runs r ON r.workspace_id = l.workspace_id WHERE r.id = ?",
        ).bind(event.agent_run_id).fetch_optional(&mut **tx).await?;
        if let Some(issue_id) = issue_id {
            super::super::issue_order::promote(tx, issue_id).await?;
        }
    }
    Ok(())
}

#[derive(FromRow)]
struct IssueStatus {
    id: Uuid,
    project_id: Uuid,
    status_id: Uuid,
    in_progress: bool,
    review_only: bool,
    agent_status_owner: Option<Uuid>,
    agent_status_return_id: Option<Uuid>,
    agent_status_manual_changed_at: Option<DateTime<Utc>>,
}

#[derive(FromRow)]
struct Attempt {
    id: Uuid,
    run_id: Uuid,
    mode: String,
    status: AgentRunStatus,
    run_status: AgentRunStatus,
    process_started_at: Option<DateTime<Utc>>,
    kanban_start_at_upgrade: Option<String>,
}

impl Attempt {
    fn implements(&self) -> bool {
        matches!(self.mode.as_str(), "code" | "goal")
    }

    fn start_order(&self) -> Option<(DateTime<Utc>, Uuid)> {
        self.process_started_at.map(|at| (at, self.id))
    }
}

async fn sync_status(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    event: &AgentEventEnvelope,
    status: AgentRunStatus,
    can_acquire: bool,
) -> Result<bool, sqlx::Error> {
    let issue: Option<IssueStatus> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        r#"
        SELECT i.id, i.project_id, i.status_id, s.kind = 'in_progress' AS in_progress, i.agent_status_owner,
               i.agent_status_return_id, i.agent_status_manual_changed_at,
               {ISSUE_REVIEW_ONLY_SQL} AS review_only
        FROM agent_runs r
        JOIN local_workspace_links l ON l.workspace_id = r.workspace_id
        JOIN local_issues i ON i.id = l.issue_id
        JOIN local_project_statuses s ON s.id = i.status_id AND s.project_id = i.project_id
        WHERE r.id = ? AND r.execution_mode IN ('code','goal','plan','review')
          AND s.kind IN ('todo','ready','in_progress','in_review','done')
          AND (r.execution_mode = 'review' OR NOT review_only)
          AND NOT EXISTS (
              SELECT 1 FROM generated_issue_workspaces g
              JOIN generated_issue_status gs ON gs.workspace_id = g.workspace_id
              WHERE g.issue_id = i.id
          )
        "#,
    )))
    .bind(event.agent_run_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(issue) = issue else {
        return Ok(false);
    };

    // The current canonical event is applied in memory. In a host batch, even
    // its preceding events can be newer than the stored Run and attempt rows.
    let attempts: Vec<Attempt> = sqlx::query_as(
        r#"
        SELECT a.id, r.id AS run_id, r.execution_mode AS mode, a.status,
               r.status AS run_status, p.process_started_at,
               p.kanban_start_at_upgrade
        FROM local_workspace_links l
        JOIN agent_runs r ON r.workspace_id = l.workspace_id
        JOIN agent_run_attempts a ON a.agent_run_id = r.id
        LEFT JOIN agent_process_registry p ON p.run_attempt_id = a.id
        WHERE l.issue_id = ? AND r.execution_mode IN ('code','goal','plan','review')
          AND (NOT ? OR r.execution_mode = 'review')
          AND (a.id IN (?, ?) OR (
              r.id != ? AND r.status IN ('pending','starting','running','awaiting_input','awaiting_approval','cancelling')
              AND a.attempt_number = (
                  SELECT MAX(peer.attempt_number) FROM agent_run_attempts peer WHERE peer.agent_run_id = r.id
              )
          ))
        "#,
    )
    .bind(issue.id)
    .bind(issue.review_only)
    .bind(event.run_attempt_id)
    .bind(issue.agent_status_owner)
    .bind(event.agent_run_id)
    .fetch_all(&mut **tx)
    .await?;
    // Compare the timestamp recorded by Host Started, at its stored precision.
    // Started can be delivered late, and equal time gives the manual edit priority.
    let is_owner = |attempt: &Attempt| Some(attempt.id) == issue.agent_status_owner;
    let after_manual_edit = |attempt: &Attempt| {
        attempt.process_started_at.is_none_or(|started| {
            issue
                .agent_status_manual_changed_at
                .is_none_or(|edited| started > edited)
        })
    };
    let can_own = |attempt: &Attempt| {
        after_manual_edit(attempt)
            && (issue.agent_status_manual_changed_at.is_some()
                || attempt.kanban_start_at_upgrade.is_none()
                || is_owner(attempt))
    };
    let participates = |attempt: &Attempt| {
        can_own(attempt)
            || (issue.agent_status_manual_changed_at.is_none()
                && attempt.kanban_start_at_upgrade.as_deref() == Some("projected"))
    };
    let Some(current) = attempts.iter().find(|a| a.id == event.run_attempt_id) else {
        return Ok(false);
    };
    let mut peers = attempts.iter().filter(|attempt| participates(attempt));
    let mut owner = peers
        .clone()
        .find(|a| Some(a.id) == issue.agent_status_owner && a.process_started_at.is_some());

    let mut return_id = issue.agent_status_return_id;
    let mut moved = false;
    if can_acquire && can_own(current) && current.process_started_at.is_some() {
        // The current Started proves that the card can move now. Pick the
        // newest known implementation start independently, including a peer
        // whose Running notification has yet to be projected.
        let next_owner = if current.implements() {
            peers
                .clone()
                .filter(|a| {
                    can_own(a)
                        && a.implements()
                        && (a.id == current.id
                            || Some(a.id) == owner.map(|owner| owner.id)
                            || (a.run_id != current.run_id && !a.run_status.is_terminal()))
                })
                .max_by_key(|a| a.start_order())
        } else {
            (!issue.in_progress && owner.is_none()).then_some(current)
        };
        if let Some(next_owner) = next_owner.filter(|next| Some(next.id) != owner.map(|a| a.id)) {
            let target = if issue.in_progress {
                Some(issue.status_id)
            } else {
                project_status(tx, issue.project_id, "in_progress").await?
            };
            if let Some(target) = target {
                return_id = (!next_owner.implements()).then_some(issue.status_id);
                if !issue.in_progress {
                    move_issue(tx, issue.id, target).await?;
                    moved = true;
                }
                // A real column change fires the ownership reset trigger first.
                set_owner(tx, issue.id, Some(next_owner.id), return_id).await?;
                owner = Some(next_owner);
            }
        }
    }

    // An ineligible Started can resolve an apparent pending peer once the host
    // supplies evidence that it started before the edit. It cannot supply an owner.
    if (participates(current) && !status.is_terminal())
        || peers.any(|a| a.run_id != current.run_id && !a.run_status.is_terminal())
    {
        return Ok(moved);
    }
    let Some(owner) = owner else {
        return Ok(moved);
    };
    let owner_status = if owner.id == current.id {
        status
    } else {
        owner.status
    };
    if !owner_status.is_terminal() {
        return Ok(moved);
    }

    let target = if owner.implements() {
        project_status(tx, issue.project_id, "in_review").await?
    } else {
        sqlx::query_scalar(
            "SELECT id FROM local_project_statuses WHERE id = ? AND project_id = ? AND kind IN ('todo','ready','in_review','done')",
        )
        .bind(return_id)
        .bind(issue.project_id)
        .fetch_optional(&mut **tx)
        .await?
    };
    if let Some(target) = target {
        move_issue(tx, issue.id, target).await?;
        return Ok(true);
    }
    set_owner(tx, issue.id, None, None).await?;
    Ok(moved)
}

async fn project_status(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    project_id: Uuid,
    kind: &str,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar("SELECT id FROM local_project_statuses WHERE project_id = ? AND kind = ?")
        .bind(project_id)
        .bind(kind)
        .fetch_optional(&mut **tx)
        .await
}

async fn move_issue(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    issue_id: Uuid,
    target: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE local_issues SET status_id = ?, updated_at = (SELECT next_updated_at FROM local_issue_next_revision WHERE id=local_issues.id) WHERE id = ?",
    )
    .bind(target)
    .bind(issue_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn set_owner(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    issue_id: Uuid,
    owner: Option<Uuid>,
    return_id: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE local_issues SET agent_status_owner = ?, agent_status_return_id = ? WHERE id = ?",
    )
    .bind(owner)
    .bind(return_id)
    .bind(issue_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
