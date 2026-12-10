//! Managed DevServer entry shared by UI, stdio and remote MCP. Database process
//! state is observation, never an application readiness/health probe.
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
};

use axum::{
    Extension, Json, Router,
    extract::{Query, State},
    routing::{get, post},
};
use db::models::{
    execution_process::{
        ExecutionProcess, ExecutionProcessRunReason, ExecutionProcessStatus, ExecutionProcessView,
    },
    repo::Repo,
    session::{CreateSession, Session},
    workspace::Workspace,
    workspace_repo::WorkspaceRepo,
};
use deployment::Deployment;
use executors::actions::{
    ExecutorAction, ExecutorActionType,
    script::{ScriptContext, ScriptRequest, ScriptRequestLanguage},
};
use serde::Deserialize;
use serde_json::{Value, json};
use services::services::container::ContainerService;
use uuid::Uuid;

use crate::{DeploymentImpl, error::ApiError};

pub(crate) async fn start_managed(
    deployment: &DeploymentImpl,
    workspace: &Workspace,
) -> Result<utils::response::ApiResponse<Vec<ExecutionProcessView>>, ApiError> {
    start_managed_observed(deployment, workspace, &mut false, None).await
}

#[derive(Default)]
struct ChangeTargets {
    scripts: Vec<ScriptTarget>,
    stop_ids: Vec<Uuid>,
}

struct ScriptTarget {
    repository_id: Uuid,
    process_id: Option<Uuid>,
    identity_unconfirmed: bool,
}

pub(crate) struct ManagedChange {
    project: Uuid,
    workspace: Uuid,
    start: bool,
    targets: ChangeTargets,
    failure: Option<String>,
    effects_possible: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Confirmation {
    Reached,
    Pending,
    Unconfirmed,
    Failed,
}

impl ManagedChange {
    pub(crate) async fn observe(&self, deployment: &DeploymentImpl) -> (Confirmation, Value) {
        let mut scripts = Vec::new();
        let mut states = Vec::new();
        if self.start {
            for target in &self.targets.scripts {
                let (state, mut process) = match target.process_id {
                    Some(id) => observe_target(deployment, id, true).await,
                    None if target.identity_unconfirmed => (Confirmation::Unconfirmed, json!({})),
                    None => (Confirmation::Failed, json!({})),
                };
                process["repository_id"] = json!(target.repository_id);
                process["confirmation"] = json!(state);
                scripts.push(process);
                states.push(state);
            }
        } else {
            for &id in &self.targets.stop_ids {
                let (state, mut process) = observe_target(deployment, id, false).await;
                process["confirmation"] = json!(state);
                scripts.push(process);
                states.push(state);
            }
        }
        let confirmed = states
            .iter()
            .filter(|&&state| state == Confirmation::Reached)
            .count();
        let overall = if (self.start && states.is_empty()) || states.contains(&Confirmation::Failed)
        {
            Confirmation::Failed
        } else if states.contains(&Confirmation::Unconfirmed) {
            Confirmation::Unconfirmed
        } else if states.contains(&Confirmation::Pending) {
            Confirmation::Pending
        } else {
            Confirmation::Reached
        };
        let reached = overall == Confirmation::Reached;
        let state = match (self.start, overall) {
            (true, Confirmation::Reached) => "running",
            (false, Confirmation::Reached) => "stopped",
            (true, Confirmation::Failed) => "start_failed",
            (true, _) => "running_unconfirmed",
            (false, _) => "stopping_or_unconfirmed",
        };
        let mut result = json!({"project_id":self.project,"workspace_id":self.workspace,
            "requested_action":if self.start {"start"} else {"stop"},"state":state,
            "operation_confirmed":reached,"target_state_observed":reached,
            "accepted":self.failure.is_none(),"failure_reason":self.failure,
            "partial":confirmed>0 && confirmed<states.len(),"processes":scripts});
        if !self.start {
            result["process_tracking_settled"] = json!(reached);
        }
        if overall == Confirmation::Failed {
            result["code"] = json!("dev_server_start_failed");
        }
        (overall, result)
    }
}

async fn observe_target(
    deployment: &DeploymentImpl,
    id: Uuid,
    start: bool,
) -> (Confirmation, Value) {
    let Ok(Some(process)) = ExecutionProcess::find_by_id(&deployment.db().pool, id).await else {
        return (Confirmation::Unconfirmed, json!({"process_id":id}));
    };
    let status = probe_target(deployment, &process, start)
        .await
        .unwrap_or(Confirmation::Unconfirmed);
    (status, process_observation(&process))
}

async fn probe_target(
    deployment: &DeploymentImpl,
    process: &ExecutionProcess,
    start: bool,
) -> Result<Confirmation, ApiError> {
    let container = deployment.container();
    Ok(if process.status == ExecutionProcessStatus::Running {
        match container.script_running(process.id).await? {
            Some(true) if start => Confirmation::Reached,
            Some(true) => Confirmation::Pending,
            Some(false) if start => Confirmation::Failed,
            _ => Confirmation::Unconfirmed,
        }
    } else {
        match container.script_settled(process.id).await? {
            true if start => Confirmation::Failed,
            true => Confirmation::Reached,
            false if !start => Confirmation::Pending,
            _ => Confirmation::Unconfirmed,
        }
    })
}

fn process_observation(process: &ExecutionProcess) -> Value {
    json!({"process_id":process.id,"session_id":process.session_id,"status":process.status,
        "exit_code":process.exit_code,"started_at":process.started_at,"completed_at":process.completed_at})
}

fn script_worktree(process: &ExecutionProcess) -> Option<&str> {
    let ExecutorActionType::ScriptRequest(script) = process.executor_action().ok()?.typ();
    script.working_dir.as_deref()
}

fn repos_with_dev_scripts(repos: &[Repo]) -> impl Iterator<Item = &Repo> {
    repos.iter().filter(|repo| {
        repo.dev_server_script
            .as_ref()
            .is_some_and(|script| !script.trim().is_empty())
    })
}

async fn start_managed_observed(
    deployment: &DeploymentImpl,
    workspace: &Workspace,
    effects_possible: &mut bool,
    mut targets: Option<&mut ChangeTargets>,
) -> Result<utils::response::ApiResponse<Vec<ExecutionProcessView>>, ApiError> {
    let pool = &deployment.db().pool;

    let _guard = lock(workspace.id).await;
    let workspace = validate(deployment, workspace.id).await?;
    let existing =
        ExecutionProcess::find_running_dev_servers_by_workspace(pool, workspace.id).await?;
    if !existing.is_empty() && targets.is_none() {
        return Ok(utils::response::ApiResponse::success(
            existing
                .into_iter()
                .map(ExecutionProcessView::from_process)
                .collect(),
        ));
    }

    let ids: Vec<Uuid> = if existing.is_empty() {
        sqlx::query_scalar("SELECT p.id FROM execution_processes p JOIN sessions s ON s.id=p.session_id WHERE s.workspace_id=? AND p.run_reason='devserver'").bind(workspace.id).fetch_all(pool).await?
    } else {
        Vec::new()
    };
    for &id in &ids {
        if !deployment.container().script_settled(id).await? {
            return Err(ApiError::Conflict(
                "Previous DevServer process cleanup is unconfirmed".into(),
            ));
        }
    }

    let repos = WorkspaceRepo::find_repos_for_workspace(pool, workspace.id).await?;
    let repos_with_dev_script: Vec<_> = repos_with_dev_scripts(&repos).collect();

    if let Some(targets) = &mut targets {
        targets.scripts = repos_with_dev_script
            .iter()
            .map(|repo| ScriptTarget {
                repository_id: repo.id,
                process_id: existing
                    .iter()
                    .find(|process| script_worktree(process) == Some(repo.worktree_name()))
                    .map(|process| process.id),
                identity_unconfirmed: false,
            })
            .collect();
    }
    if !existing.is_empty() {
        return Ok(utils::response::ApiResponse::success(
            existing
                .into_iter()
                .map(ExecutionProcessView::from_process)
                .collect(),
        ));
    }

    if repos_with_dev_script.is_empty() {
        return Ok(utils::response::ApiResponse::error(
            "No dev server script configured for any repository in this workspace",
        ));
    }

    let session = match Session::find_latest_by_workspace_id(pool, workspace.id).await? {
        Some(s) => s,
        None => {
            *effects_possible = true;
            Session::create(
                pool,
                &CreateSession {
                    executor: Some("dev-server".to_string()),
                    name: None,
                },
                Uuid::new_v4(),
                workspace.id,
            )
            .await?
        }
    };

    let mut execution_processes = Vec::new();
    for (index, repo) in repos_with_dev_script.into_iter().enumerate() {
        let executor_action = ExecutorAction::new(
            ExecutorActionType::ScriptRequest(ScriptRequest {
                script: repo.dev_server_script.clone().unwrap(),
                language: ScriptRequestLanguage::Bash,
                context: ScriptContext::DevServer,
                working_dir: Some(repo.worktree_name().to_owned()),
            }),
            None,
        );

        *effects_possible = true;
        let execution_process = deployment
            .container()
            .start_execution(
                &workspace,
                &session,
                &executor_action,
                &ExecutionProcessRunReason::DevServer,
            )
            .await;
        if let Some(targets) = &mut targets {
            let target = &mut targets.scripts[index];
            match &execution_process {
                Ok(process) => target.process_id = Some(process.id),
                Err(_) => match process_records(pool, workspace.id).await {
                    Ok(records) => {
                        target.process_id = records
                            .iter()
                            .find(|process| {
                                !ids.contains(&process.id)
                                    && script_worktree(process) == Some(repo.worktree_name())
                            })
                            .map(|process| process.id)
                    }
                    Err(_) => target.identity_unconfirmed = true,
                },
            }
        }
        execution_processes.push(execution_process?);
    }

    Ok(utils::response::ApiResponse::success(
        execution_processes
            .into_iter()
            .map(ExecutionProcessView::from_process)
            .collect(),
    ))
}
// Weak entries avoid retaining one mutex per deleted Workspace indefinitely.
type Locks = HashMap<Uuid, std::sync::Weak<tokio::sync::Mutex<()>>>;
static LOCKS: LazyLock<Mutex<Locks>> = LazyLock::new(|| Mutex::new(HashMap::new()));
pub(crate) async fn lock(id: Uuid) -> tokio::sync::OwnedMutexGuard<()> {
    let mutex = {
        let mut locks = LOCKS.lock().expect("DevServer lock map");
        locks.retain(|_, v| v.strong_count() > 0);
        let mutex = locks.get(&id).and_then(|v| v.upgrade()).unwrap_or_default();
        locks.insert(id, Arc::downgrade(&mutex));
        mutex
    };
    mutex.lock_owned().await
}

pub(crate) async fn validate(deployment: &DeploymentImpl, id: Uuid) -> Result<Workspace, ApiError> {
    let pool = &deployment.db().pool;
    let workspace = Workspace::find_by_id(pool, id)
        .await?
        .ok_or(ApiError::Workspace(
            db::models::workspace::WorkspaceError::WorkspaceNotFound,
        ))?;
    workspace.require_interactive()?;
    if workspace.archived || workspace.worktree_deleted {
        return Err(ApiError::Conflict(
            "Workspace is archived or its worktree is deleted".into(),
        ));
    }
    if db::models::integration::workspace_owner(pool, id)
        .await?
        .is_some()
    {
        return Err(ApiError::Conflict(
            "Workspace reserved by Integration".into(),
        ));
    }
    Ok(workspace)
}

pub(crate) async fn require_target(
    pool: &sqlx::SqlitePool,
    project: Uuid,
    workspace: Uuid,
) -> Result<(), ApiError> {
    let belongs: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM local_workspace_links l JOIN local_issues i ON i.id=l.issue_id AND i.project_id=l.project_id WHERE l.workspace_id=? AND l.project_id=?)")
        .bind(workspace).bind(project).fetch_one(pool).await?;
    if !belongs {
        return Err(ApiError::Conflict(
            "Workspace does not belong to Project".into(),
        ));
    }
    Ok(())
}
async fn require_runtime_target(
    pool: &sqlx::SqlitePool,
    project: Uuid,
    workspace: Uuid,
) -> Result<(), ApiError> {
    let owners:Vec<Uuid>=sqlx::query_scalar("SELECT project_id FROM local_workspace_links WHERE workspace_id=?1 UNION SELECT project_id FROM integration_runs WHERE workspace_id=?1").bind(workspace).fetch_all(pool).await?;
    let belongs = owners.as_slice() == (!project.is_nil()).then_some(project).as_slice();
    if !belongs {
        return Err(ApiError::Conflict(
            "Workspace does not belong to Project".into(),
        ));
    }
    Ok(())
}

pub(crate) async fn process_records(
    pool: &sqlx::SqlitePool,
    workspace: Uuid,
) -> Result<Vec<ExecutionProcess>, sqlx::Error> {
    // Retain the latest result for every repository script as well as any
    // older still-running processes. A partial multi-repository launch must
    // not hide a failed script behind another script which remains running.
    let processes: Vec<ExecutionProcess> = sqlx::query_as(
        "WITH records AS (SELECT p.*, p.rowid AS record_order, ROW_NUMBER() OVER (PARTITION BY json_extract(p.executor_action,'$.typ.working_dir') ORDER BY p.created_at DESC,p.rowid DESC) AS latest FROM execution_processes p JOIN sessions s ON s.id=p.session_id WHERE s.workspace_id=? AND p.run_reason='devserver') SELECT id,session_id,run_reason,executor_action,status,exit_code,dropped,started_at,completed_at,created_at,updated_at FROM records WHERE latest=1 OR status='running' ORDER BY created_at DESC,record_order DESC"
    ).bind(workspace).fetch_all(pool).await?;
    Ok(processes)
}

pub(crate) async fn status(
    deployment: &DeploymentImpl,
    project: Uuid,
    workspace: Uuid,
) -> Result<Value, ApiError> {
    let pool = &deployment.db().pool;
    require_runtime_target(pool, project, workspace).await?;
    let current = Workspace::find_by_id(pool, workspace)
        .await?
        .ok_or(ApiError::Workspace(
            db::models::workspace::WorkspaceError::WorkspaceNotFound,
        ))?;
    current.require_interactive()?;
    let processes = process_records(pool, workspace).await?;
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT p.id FROM execution_processes p JOIN sessions s ON s.id=p.session_id WHERE s.workspace_id=? AND p.run_reason='devserver'").bind(workspace).fetch_all(pool).await?;
    let mut settled = true;
    for id in ids {
        settled &= deployment.container().script_settled(id).await?;
    }
    let running = processes
        .iter()
        .any(|p| p.status == ExecutionProcessStatus::Running);
    let mut running_verified = false;
    let mut partial = false;
    if running {
        let repos = WorkspaceRepo::find_repos_for_workspace(pool, workspace).await?;
        let mut expected = 0;
        let mut verified = 0;
        for repo in repos_with_dev_scripts(&repos) {
            expected += 1;
            if let Some(process) = processes.iter().find(|process| {
                process.status == ExecutionProcessStatus::Running
                    && script_worktree(process) == Some(repo.worktree_name())
            }) && probe_target(deployment, process, true).await? == Confirmation::Reached
            {
                verified += 1;
            }
        }
        if expected == 0 {
            running_verified = true;
            for process in &processes {
                if process.status == ExecutionProcessStatus::Running {
                    running_verified &=
                        probe_target(deployment, process, true).await? == Confirmation::Reached;
                }
            }
        } else {
            running_verified = verified == expected;
            partial = verified > 0 && verified < expected;
        }
    }
    let processes: Vec<_> = processes.iter().map(process_observation).collect();
    Ok(
        json!({"project_id":project,"workspace_id":workspace,"observed_at":chrono::Utc::now(),"state":if running_verified {"running"} else if running {"running_unconfirmed"} else if settled {"stopped"} else {"stopping_or_unconfirmed"},"partial":partial,"process_tracking_settled":settled,"processes":processes,"observation":"managed process records; application readiness and health are not checked"}),
    )
}

pub(crate) async fn request_change(
    deployment: &DeploymentImpl,
    project: Uuid,
    workspace: Uuid,
    start: bool,
) -> Result<ManagedChange, ApiError> {
    // Same admission boundary as UI mutations, including Integration reservations.
    let _admission = services::services::integration_admission::MUTATIONS
        .lock()
        .await;
    dispatch_change(deployment, project, workspace, start).await
}

async fn dispatch_change(
    deployment: &DeploymentImpl,
    project: Uuid,
    workspace: Uuid,
    start: bool,
) -> Result<ManagedChange, ApiError> {
    let mut targets = ChangeTargets::default();
    require_runtime_target(&deployment.db().pool, project, workspace).await?;
    let current = validate(deployment, workspace).await?;
    let mut failure = None;
    let mut effects_possible = false;
    let action: Result<(), ApiError> = async {
        if start {
            let response = start_managed_observed(deployment, &current, &mut effects_possible, Some(&mut targets)).await?;
            if !response.is_success() {
                failure = response.message().map(str::to_owned);
            }
        } else {
            let _guard = lock(workspace).await;
            validate(deployment, workspace).await?;
            targets.stop_ids = sqlx::query_scalar("SELECT p.id FROM execution_processes p JOIN sessions s ON s.id=p.session_id WHERE s.workspace_id=? AND p.run_reason='devserver'").bind(workspace).fetch_all(&deployment.db().pool).await?;
            for &id in &targets.stop_ids {
                let Some(process) = ExecutionProcess::find_by_id(&deployment.db().pool, id).await? else { continue; };
                if process.status != ExecutionProcessStatus::Running && deployment.container().script_settled(id).await? { continue; }
                effects_possible = true;
                if deployment.container().stop_execution(&process, ExecutionProcessStatus::Killed).await.is_err() {
                    failure = Some("Managed DevServer stop failed; inspect current process state".to_owned());
                }
            }
        }
        Ok(())
    }.await;
    if let Err(error) = action {
        if !effects_possible {
            return Err(error);
        }
        tracing::error!("Managed DevServer action outcome unconfirmed");
        failure = Some(
            "Managed DevServer action outcome unconfirmed; inspect current process state"
                .to_owned(),
        );
    }
    Ok(ManagedChange {
        project,
        workspace,
        start,
        targets,
        failure,
        effects_possible,
    })
}

fn change_failure_diagnostic(effects_possible: bool) -> utils::mcp_error::Diagnostic {
    use utils::mcp_error::{Category, Diagnostic, Outcome};
    Diagnostic::new(
        if effects_possible {
            Category::OutcomeUnknown
        } else {
            Category::Validation
        },
        if effects_possible {
            Outcome::Unknown
        } else {
            Outcome::Failed
        },
    )
}

#[cfg(test)]
mod error_contract_tests {
    use super::*;
    #[test]
    fn mutation_phase_controls_failure_outcome() {
        let preflight = change_failure_diagnostic(false).value();
        assert_eq!(preflight["category"], "validation");
        assert_eq!(preflight["outcome"], "failed");
        let partial = change_failure_diagnostic(true).value();
        assert_eq!(partial["outcome"], "unknown");
        assert_eq!(partial["recovery"], "inspect_receipt_and_state");
    }
}

#[derive(Deserialize)]
pub(super) struct Target {
    project_id: Uuid,
}
pub(super) fn router() -> Router<DeploymentImpl> {
    Router::new()
        .route("/status", get(read))
        .route("/start", post(start))
        .route("/stop", post(stop))
}
async fn read(
    Extension(w): Extension<Workspace>,
    State(d): State<DeploymentImpl>,
    Query(t): Query<Target>,
) -> Result<Json<utils::response::ApiResponse<Value>>, ApiError> {
    require_target(&d.db().pool, t.project_id, w.id).await?;
    Ok(Json(utils::response::ApiResponse::success(
        status(&d, t.project_id, w.id).await?,
    )))
}
// Middleware holds MUTATIONS for HTTP. MCP acquires it in request_change().
async fn http_change(
    d: DeploymentImpl,
    w: Workspace,
    t: Target,
    start: bool,
) -> Result<Json<utils::response::ApiResponse<Value>>, ApiError> {
    require_target(&d.db().pool, t.project_id, w.id).await?;
    let change = dispatch_change(&d, t.project_id, w.id, start).await?;
    let (_, mut observed) = change.observe(&d).await;
    observed["observed_at"] = json!(chrono::Utc::now());
    observed["observation"] =
        json!("managed process records; application readiness and health are not checked");
    if change.failure.is_some() {
        observed["error"] = change_failure_diagnostic(change.effects_possible).value();
    }
    Ok(Json(utils::response::ApiResponse::success(observed)))
}
async fn start(
    Extension(w): Extension<Workspace>,
    State(d): State<DeploymentImpl>,
    Query(t): Query<Target>,
) -> Result<Json<utils::response::ApiResponse<Value>>, ApiError> {
    http_change(d, w, t, true).await
}
async fn stop(
    Extension(w): Extension<Workspace>,
    State(d): State<DeploymentImpl>,
    Query(t): Query<Target>,
) -> Result<Json<utils::response::ApiResponse<Value>>, ApiError> {
    http_change(d, w, t, false).await
}
