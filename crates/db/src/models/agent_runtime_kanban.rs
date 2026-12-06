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
    let promote = current_projection && (starting || entering_wait || terminal);
    if !(can_acquire || terminal || promote) {
        return Ok(());
    }
    let link: Option<(Uuid, bool, DateTime<Utc>, DateTime<Utc>)> = sqlx::query_as(
        "SELECT l.issue_id, COALESCE(r.execution_mode = 'review', 0), r.created_at, l.created_at
         FROM local_workspace_links l JOIN agent_runs r ON r.workspace_id = l.workspace_id
         WHERE r.id = ?",
    )
    .bind(event.agent_run_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((issue_id, review, run_created_at, linked_at)) = link else {
        return Ok(());
    };
    // A review admitted under an earlier link cannot move or promote its new Issue.
    if review && run_created_at < linked_at {
        return Ok(());
    }

    let moved = if can_acquire || terminal {
        sync_status(tx, issue_id, review, event, status, can_acquire).await?
    } else {
        false
    };
    if moved || promote {
        super::super::issue_order::promote(tx, issue_id).await?;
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
    run_created_at: DateTime<Utc>,
    linked_at: DateTime<Utc>,
}

impl Attempt {
    fn implements(&self) -> bool {
        matches!(self.mode.as_str(), "code" | "goal")
    }

    fn start_order(&self) -> Option<(DateTime<Utc>, Uuid)> {
        self.process_started_at.map(|at| (at, self.id))
    }
}

async fn load_issue(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    issue_id: Uuid,
) -> Result<Option<IssueStatus>, sqlx::Error> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        r#"
        SELECT i.id, i.project_id, i.status_id, s.kind = 'in_progress' AS in_progress, i.agent_status_owner,
               i.agent_status_return_id, i.agent_status_manual_changed_at,
               {ISSUE_REVIEW_ONLY_SQL} AS review_only
        FROM local_issues i
        JOIN local_project_statuses s ON s.id = i.status_id AND s.project_id = i.project_id
        WHERE i.id = ? AND s.kind IN ('todo','ready','in_progress','in_review','done')
          AND NOT EXISTS (
              SELECT 1 FROM generated_issue_workspaces g
              JOIN generated_issue_status gs ON gs.workspace_id = g.workspace_id
              WHERE g.issue_id = i.id
          )
        "#,
    )))
    .bind(issue_id)
    .fetch_optional(&mut **tx)
    .await
}

async fn sync_status(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    issue_id: Uuid,
    review: bool,
    event: &AgentEventEnvelope,
    status: AgentRunStatus,
    can_acquire: bool,
) -> Result<bool, sqlx::Error> {
    let Some(issue) = load_issue(tx, issue_id)
        .await?
        .filter(|issue| review || !issue.review_only)
    else {
        return Ok(false);
    };

    // The current canonical event is applied in memory. In a host batch, even
    // its preceding events can be newer than the stored Run and attempt rows.
    let attempts = linked_attempts(tx, &issue, Some(event)).await?;
    let Some(current) = attempts.iter().find(|a| a.id == event.run_attempt_id) else {
        return Ok(false);
    };
    let mut peers = attempts
        .iter()
        .filter(|attempt| issue.participates(attempt));
    let mut owner = peers
        .clone()
        .find(|a| issue.owns(a) && (issue.review_only || a.process_started_at.is_some()));

    let mut return_id = issue.agent_status_return_id;
    let mut moved = false;
    if can_acquire && issue.can_own(current) && current.process_started_at.is_some() {
        // The current Started proves that the card can move now. Pick the
        // newest known implementation start independently, including a peer
        // whose Running notification has yet to be projected.
        let next_owner = if current.implements() {
            peers
                .clone()
                .filter(|a| {
                    issue.can_own(a)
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
    if (issue.participates(current) && !status.is_terminal())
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

    Ok(finish_transition(tx, &issue, owner.implements(), return_id).await? || moved)
}

async fn linked_attempts(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    issue: &IssueStatus,
    current: Option<&AgentEventEnvelope>,
) -> Result<Vec<Attempt>, sqlx::Error> {
    sqlx::query_as(
        r#"
        SELECT a.id, r.id AS run_id, r.execution_mode AS mode, a.status,
               r.status AS run_status, p.process_started_at,
               p.kanban_start_at_upgrade, r.created_at AS run_created_at, l.created_at AS linked_at
        FROM local_workspace_links l
        JOIN agent_runs r ON r.workspace_id = l.workspace_id
        JOIN agent_run_attempts a ON a.agent_run_id = r.id
        LEFT JOIN agent_process_registry p ON p.run_attempt_id = a.id
        WHERE l.issue_id = ? AND r.execution_mode IN ('code','goal','plan','review')
          AND (NOT ? OR r.execution_mode = 'review')
          AND (a.id IN (?, ?) OR (
              r.id IS NOT ? AND r.status IN ('pending','starting','running','awaiting_input','awaiting_approval','cancelling')
              AND a.attempt_number = (
                  SELECT MAX(peer.attempt_number) FROM agent_run_attempts peer WHERE peer.agent_run_id = r.id
              )
          ))
        "#,
    )
    .bind(issue.id)
    .bind(issue.review_only)
    .bind(current.map(|event| event.run_attempt_id))
    .bind(issue.agent_status_owner)
    .bind(current.map(|event| event.agent_run_id))
    .fetch_all(&mut **tx)
    .await
}

impl IssueStatus {
    fn owns(&self, attempt: &Attempt) -> bool {
        self.agent_status_owner == Some(attempt.id)
    }

    fn can_own(&self, attempt: &Attempt) -> bool {
        // A manual edit wins over a delayed Host Started at the same timestamp.
        attempt.process_started_at.is_none_or(|started| {
            self.agent_status_manual_changed_at
                .is_none_or(|edited| started > edited)
        }) && (self.agent_status_manual_changed_at.is_some()
            || attempt.kanban_start_at_upgrade.is_none()
            || self.owns(attempt))
    }

    fn participates(&self, attempt: &Attempt) -> bool {
        (attempt.mode != "review" || attempt.run_created_at >= attempt.linked_at)
            && (self.can_own(attempt)
                || (self.agent_status_manual_changed_at.is_none()
                    && attempt.kanban_start_at_upgrade.as_deref() == Some("projected")))
    }
}

/// Unlink and settle a TODO review's temporary column in the same write transaction.
pub async fn unlink_workspace_from_issue(
    pool: &sqlx::SqlitePool,
    workspace_id: Uuid,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let issue_id: Option<Uuid> = sqlx::query_scalar(
        "DELETE FROM local_workspace_links WHERE workspace_id = ? RETURNING issue_id",
    )
    .bind(workspace_id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(issue_id) = issue_id {
        if let Some(issue) = load_issue(&mut tx, issue_id)
            .await?
            .filter(|issue| issue.in_progress && issue.review_only)
        {
            let attempts = linked_attempts(&mut tx, &issue, None).await?;
            let active = attempts
                .iter()
                .filter(|a| issue.participates(a) && !a.run_status.is_terminal());
            if let Some(peer) = active.max_by_key(|a| (issue.owns(a), a.start_order(), a.id)) {
                if !issue.owns(peer) {
                    // An already admitted peer can keep this transition alive even
                    // if it finishes before it ever acquires a process.
                    set_owner(
                        &mut tx,
                        issue.id,
                        Some(peer.id),
                        issue.agent_status_return_id,
                    )
                    .await?;
                }
            } else if finish_transition(&mut tx, &issue, false, issue.agent_status_return_id)
                .await?
            {
                super::super::issue_order::promote(&mut tx, issue.id).await?;
            }
        }
    }
    tx.commit().await
}

async fn finish_transition(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    issue: &IssueStatus,
    implements: bool,
    return_id: Option<Uuid>,
) -> Result<bool, sqlx::Error> {
    let target = if implements {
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
    Ok(false)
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
