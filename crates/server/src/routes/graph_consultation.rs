//! A Project's graph consultation uses an ordinary Issue and Workspace.
use std::{collections::BTreeSet, io::Write, path::Path as FsPath};

use api_types::CreateIssueRequest;
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    routing::get,
};
use db::models::{
    repo::Repo,
    requests::WorkspaceRepoInput,
    scratch::{Scratch, ScratchPayload, ScratchType},
    workspace::Workspace,
    workspace_repo::WorkspaceRepo,
};
use deployment::Deployment;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use server_access::{Lease, Principal};
use services::services::{container::ContainerService, workspace_lifecycle};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use utils::response::ApiResponse;
use uuid::Uuid;

use super::{kanban_graph, local_remote, workspaces};
use crate::{DeploymentImpl, error::ApiError};

const TITLE: &str = "プロジェクト相談";
const MAX_CONTEXT_BYTES: usize = 8 * 1024 * 1024;
// Provisioning is infrequent. Serial admission keeps retries from allocating
// two normal Issues while the stable identity is being recorded.
static PROVISION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(super) fn router() -> Router<DeploymentImpl> {
    Router::new()
        .route(
            "/projects/{project}/graph-consultation",
            get(read).post(prepare),
        )
        .layer(DefaultBodyLimit::max(MAX_CONTEXT_BYTES))
}

#[derive(Debug, Clone, Copy)]
struct Destination {
    issue: Uuid,
    workspace: Uuid,
    archived: bool,
}

#[derive(Serialize)]
struct Found {
    workspace_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, Serialize)]
struct Relation {
    source: Uuid,
    target: Uuid,
    kind: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    evidence: Vec<Value>,
}

#[derive(Debug, Deserialize, Serialize)]
struct Capture {
    issue_ids: BTreeSet<Uuid>,
    origin: String,
    heading: String,
    anchor: Option<Uuid>,
    focus: Option<Uuid>,
    #[serde(default)]
    conditions: Value,
    relationships: Vec<Relation>,
    graph_revision: String,
    code_history_state: String,
    code_history_revision: String,
}

#[derive(Deserialize)]
struct Prepare {
    capture: Capture,
    workspace_id: Option<Uuid>,
}

#[derive(Serialize)]
struct Prepared {
    workspace_id: Uuid,
    graph_snapshot_id: String,
}

async fn destination(pool: &SqlitePool, project: Uuid) -> Result<Option<Destination>, ApiError> {
    let row: Option<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT id, json_extract(extension_metadata,'$.graph_consultation_workspace'), archived
         FROM local_issues WHERE project_id=? AND
           json_type(extension_metadata,'$.graph_consultation_workspace')='text'
         ORDER BY created_at,id LIMIT 1",
    )
    .bind(project)
    .fetch_optional(pool)
    .await?;
    row.map(|(issue, workspace, archived)| {
        Ok(Destination {
            issue,
            workspace: Uuid::parse_str(&workspace)
                .map_err(|_| ApiError::Conflict("Invalid Project consultation identity".into()))?,
            archived,
        })
    })
    .transpose()
}

async fn lookup(
    pool: &SqlitePool,
    project: Uuid,
    target: Destination,
) -> Result<Option<Workspace>, ApiError> {
    if target.archived {
        return Err(ApiError::Conflict(
            "Restore the archived consultation Issue first".into(),
        ));
    }
    let workspace = Workspace::find_by_id(pool, target.workspace).await?;
    if let Some(workspace) = &workspace {
        workspace.require_interactive()?;
        let linked: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM local_workspace_links
             WHERE workspace_id=? AND project_id=? AND issue_id=?)",
        )
        .bind(target.workspace)
        .bind(project)
        .bind(target.issue)
        .fetch_one(pool)
        .await?;
        if !linked || workspace.archived || workspace.worktree_deleted {
            return Err(ApiError::Conflict(
                "The consultation Workspace is archived, removed, or no longer linked".into(),
            ));
        }
    }
    Ok(workspace)
}

async fn read(
    State(d): State<DeploymentImpl>,
    Extension(actor): Extension<Principal>,
    Extension(lease): Extension<Lease>,
    Path(project): Path<Uuid>,
) -> Result<Json<ApiResponse<Found>>, ApiError> {
    if !actor.scopes.contains("lvk:read") {
        return Err(ApiError::Forbidden(
            "Project read permission required".into(),
        ));
    }
    let pool = &d.db().pool;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM projects WHERE id=?)")
        .bind(project)
        .fetch_one(pool)
        .await?;
    if !exists {
        return Err(ApiError::BadRequest("Project not found".into()));
    }
    let workspace_id = match destination(pool, project).await? {
        Some(target) => lookup(pool, project, target).await?.map(|w| w.id),
        None => None,
    };
    if !lease.is_valid().await {
        return Err(ApiError::Unauthorized);
    }
    Ok(Json(ApiResponse::success(Found { workspace_id })))
}

async fn repos_for_project(
    d: &DeploymentImpl,
    project: Uuid,
) -> Result<Vec<WorkspaceRepoInput>, ApiError> {
    let pool = &d.db().pool;
    let ids = local_remote::project_creation_repository_ids(pool, project)
        .await
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    let preset = match Scratch::find_by_id(pool, project, &ScratchType::ProjectRepoDefaults).await?
    {
        Some(scratch) => match scratch.payload {
            ScratchPayload::ProjectRepoDefaults(defaults) => defaults.repos,
            _ => Vec::new(),
        },
        None => Vec::new(),
    };
    let mut repos = Vec::new();
    for id in ids {
        let repo = Repo::find_by_id(pool, id)
            .await?
            .ok_or_else(|| ApiError::Conflict("A Project repository is unavailable".into()))?;
        let branch = preset
            .iter()
            .find(|r| r.repo_id == id && !r.target_branch.trim().is_empty())
            .map(|r| r.target_branch.clone())
            .or(repo.default_target_branch)
            .map(Ok)
            .unwrap_or_else(|| d.git().get_current_branch(&repo.path))?;
        if !d.git().check_branch_exists(&repo.path, &branch)? {
            return Err(ApiError::Conflict(
                "A Project base branch is unavailable".into(),
            ));
        }
        repos.push(WorkspaceRepoInput {
            repo_id: id,
            target_branch: branch,
        });
    }
    if repos.is_empty() {
        return Err(ApiError::GraphConsultationWorkingLocation);
    }
    Ok(repos)
}

async fn provision(
    d: &DeploymentImpl,
    project: Uuid,
    expected: Option<Uuid>,
) -> Result<Workspace, ApiError> {
    let _guard = PROVISION.lock().await;
    let pool = &d.db().pool;
    let existing = destination(pool, project).await?;
    if let Some(target) = existing
        && let Some(ws) = lookup(pool, project, target).await?
    {
        if expected.is_some_and(|id| id != ws.id) {
            return Err(ApiError::Conflict(
                "The consultation Workspace changed".into(),
            ));
        }
        if WorkspaceRepo::find_repos_for_workspace(pool, ws.id)
            .await?
            .is_empty()
        {
            let repos = repos_for_project(d, project).await?;
            d.workspace_manager()
                .load_managed_workspace(ws.clone())
                .await?
                .add_repositories(&repos, d.git())
                .await?;
        }
        return Ok(ws);
    }
    if expected.is_some() {
        return Err(ApiError::Conflict(
            "The consultation Workspace no longer exists".into(),
        ));
    }
    let repos = repos_for_project(d, project).await?;
    let target = if let Some(target) = existing {
        target
    } else {
        let status: Uuid = sqlx::query_scalar(
            "SELECT id FROM local_project_statuses WHERE project_id=? AND kind='todo'",
        )
        .bind(project)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| ApiError::BadRequest("Project Todo status is unavailable".into()))?;
        let workspace = Uuid::new_v4();
        let issue = local_remote::create_local_issue(pool, CreateIssueRequest {
            id: None, project_id: project, status_id: status, title: TITLE.into(),
            description: Some("カンバングラフで選んだ仕事の目的・成果・変遷を調べるプロジェクト相談用です。会話はリンク済みWorkspaceの通常Sessionに保存します。".into()),
            acceptance_criteria: None,
            priority: None, start_date: None, target_date: None, completed_at: None,
            sort_order: Some(0.0), parent_issue_id: None, parent_issue_sort_order: None,
            extension_metadata: json!({"graph_consultation_workspace":workspace}),
        }).await?;
        Destination {
            issue: issue.id,
            workspace,
            archived: false,
        }
    };
    // Use the same Issue lock that coordinates ordinary Workspace linking and
    // Issue archival. A partially prepared linked Workspace can be retried.
    let _issue = local_remote::issue_archive::lock_issue(target.issue).await;
    local_remote::issue_archive::require_unarchived(pool, project, target.issue).await?;
    let workspace = workspaces::create::create_workspace_record_with_identity(
        d,
        Some(TITLE.into()),
        None,
        target.workspace,
    )
    .await?;
    if let Err(error) =
        workspaces::links::link_new_workspace_to_issue(pool, &workspace, project, target.issue)
            .await
    {
        sqlx::query("DELETE FROM workspaces WHERE id=? AND NOT EXISTS(SELECT 1 FROM local_workspace_links WHERE workspace_id=?)")
            .bind(workspace.id).bind(workspace.id).execute(pool).await?;
        return Err(error);
    }
    let mut managed = d
        .workspace_manager()
        .load_managed_workspace(workspace.clone())
        .await?;
    managed.add_repositories(&repos, d.git()).await?;
    Ok(workspace)
}

fn validate_capture(capture: &Capture, eligible: &BTreeSet<Uuid>) -> Result<(), ApiError> {
    if !capture.issue_ids.is_subset(eligible)
        || capture
            .anchor
            .is_some_and(|id| !capture.issue_ids.contains(&id))
        || capture
            .focus
            .is_some_and(|id| !capture.issue_ids.contains(&id))
        || capture.relationships.iter().any(|r| {
            !capture.issue_ids.contains(&r.source) || !capture.issue_ids.contains(&r.target)
        })
    {
        return Err(ApiError::Conflict(
            "Graph membership changed. Reload the graph before asking.".into(),
        ));
    }
    Ok(())
}

async fn issue_sources(
    pool: &SqlitePool,
    project: Uuid,
    ids: &BTreeSet<Uuid>,
) -> Result<Vec<Value>, ApiError> {
    use sqlx::Row;
    let rows = sqlx::query(
        "SELECT i.id,i.simple_id,i.title,i.created_at,s.name AS status,i.archived,
                i.current_version_id,v.version_number,v.revision AS version_revision
         FROM local_issues i LEFT JOIN local_project_statuses s ON i.status_id=s.id
         LEFT JOIN issue_versions v ON v.id=i.current_version_id WHERE i.project_id=? ORDER BY i.issue_number",
    ).bind(project).fetch_all(pool).await?;
    let manifests = sqlx::query(
        "SELECT i.id AS issue_id,m.id AS run_id,m.repository_id,
                json_extract(m.payload,'$.created_at') AS recorded_at,
                json_extract(m.payload,'$.workspace_id') AS workspace_id,
                json_extract(m.payload,'$.base_commit') AS base_commit,
                json_extract(m.payload,'$.source_commit') AS source_commit,
                substr(json_extract(m.payload,'$.summary'),1,600) AS summary
         FROM local_issues i JOIN repository_change_manifests m
           ON lower(hex(i.id))=lower(replace(json_extract(m.payload,'$.task_id'),'-',''))
         WHERE i.project_id=? ORDER BY recorded_at DESC,run_id",
    )
    .bind(project)
    .fetch_all(pool)
    .await?;
    let mut latest = std::collections::HashMap::new();
    for row in manifests {
        let id: Uuid = row.try_get("issue_id")?;
        if !ids.contains(&id) || latest.contains_key(&id) {
            continue;
        }
        let repository: Uuid = row.try_get("repository_id")?;
        let run: Uuid = row.try_get("run_id")?;
        latest.insert(
            id,
            json!({
                "run_id": run,
                "manifest_url": format!("/api/repos/{repository}/change-manifests/{run}"),
                "repository_id": repository,
                "recorded_at": row.try_get::<Option<String>,_>("recorded_at")?,
                "workspace_id": row.try_get::<Option<String>,_>("workspace_id")?,
                "base_commit": row.try_get::<Option<String>,_>("base_commit")?,
                "source_commit": row.try_get::<Option<String>,_>("source_commit")?,
                "summary": row.try_get::<Option<String>,_>("summary")?
            }),
        );
    }
    rows.into_iter()
        .filter_map(|row| {
            let id = match row.try_get::<Uuid, _>("id") {
                Ok(id) if !ids.contains(&id) => return None,
                Ok(id) => id,
                Err(error) => return Some(Err(error.into())),
            };
            Some((|| {
                Ok(json!({
                    "id":id,
                    "number":row.try_get::<String,_>("simple_id")?,
                    "title":row.try_get::<String,_>("title")?,
                    "created_at":row.try_get::<String,_>("created_at")?,
                    "status":row.try_get::<Option<String>,_>("status")?,
                    "archived":row.try_get::<bool,_>("archived")?,
                    "version_id":row.try_get::<Option<Uuid>,_>("current_version_id")?,
                    "version_number":row.try_get::<Option<i64>,_>("version_number")?,
                    "version_revision":row.try_get::<Option<i64>,_>("version_revision")?,
                    "manifest":latest.remove(&id),
                }))
            })())
        })
        .collect()
}

fn save_context(root: &FsPath, bytes: &[u8]) -> Result<String, ApiError> {
    let root = root.canonicalize()?;
    let mut folder = root.clone();
    for part in services::services::graph_consultation::DIRECTORY.split('/') {
        folder.push(part);
        match std::fs::create_dir(&folder) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        if !std::fs::symlink_metadata(&folder)?.file_type().is_dir() {
            return Err(ApiError::Conflict(
                "Unsafe consultation context directory".into(),
            ));
        }
    }
    let id = format!("{:x}", Sha256::digest(bytes));
    let path = folder.join(format!("{id}.json"));
    let mut file = tempfile::NamedTempFile::new_in(&folder)?;
    file.write_all(bytes)?;
    match file.persist_noclobber(&path) {
        Ok(_) => {}
        Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
            if !std::fs::symlink_metadata(&path)?.file_type().is_file()
                || std::fs::metadata(&path)?.len() != bytes.len() as u64
                || std::fs::read(&path)? != bytes
            {
                return Err(ApiError::Conflict(
                    "Stored consultation context differs".into(),
                ));
            }
        }
        Err(e) => return Err(e.error.into()),
    }
    Ok(id)
}

async fn prepare(
    State(d): State<DeploymentImpl>,
    Extension(actor): Extension<Principal>,
    Extension(lease): Extension<Lease>,
    Path(project): Path<Uuid>,
    Json(payload): Json<Prepare>,
) -> Result<Json<ApiResponse<Prepared>>, ApiError> {
    if !actor.scopes.contains("lvk:write") || !actor.scopes.contains("lvk:read") {
        return Err(ApiError::Forbidden(
            "Project read and write permission required".into(),
        ));
    }
    let pool = &d.db().pool;
    let (_, population, _) = kanban_graph::snapshot(pool, project, false).await?;
    validate_capture(&payload.capture, &population.into_iter().collect())?;
    let issues = issue_sources(pool, project, &payload.capture.issue_ids).await?;
    if issues.len() != payload.capture.issue_ids.len() {
        return Err(ApiError::Conflict(
            "Graph membership changed. Reload the graph before asking.".into(),
        ));
    }
    if !lease.is_valid().await {
        return Err(ApiError::Unauthorized);
    }
    let workspace = provision(&d, project, payload.workspace_id).await?;
    let repos =
        WorkspaceRepo::find_repos_with_target_branch_for_workspace(pool, workspace.id).await?;
    let mut revisions = Vec::new();
    for entry in repos {
        let repo = entry.repo;
        let revision = d
            .git()
            .get_branch_oid(&repo.path, &entry.target_branch)
            .ok();
        revisions.push(json!({"repository_id":repo.id, "name":repo.display_name,
            "base_branch":entry.target_branch,"current_base_revision":revision}));
    }
    let bytes = serde_json::to_vec_pretty(&json!({
        "project_id":project, "repositories":revisions,
        "view_at_send":payload.capture, "issues":issues,
    }))
    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    if bytes.len() > MAX_CONTEXT_BYTES {
        return Err(ApiError::BadRequest(
            "Consultation context is too large. Narrow the graph selection.".into(),
        ));
    }
    if !lease.is_valid().await {
        return Err(ApiError::Unauthorized);
    }
    let guard = workspace_lifecycle::lock(workspace.id).await;
    let workspace = lookup(
        pool,
        project,
        destination(pool, project)
            .await?
            .filter(|target| target.workspace == workspace.id)
            .ok_or_else(|| ApiError::Conflict("The consultation Workspace changed".into()))?,
    )
    .await?
    .ok_or_else(|| ApiError::Conflict("The consultation Workspace no longer exists".into()))?;
    let root = d
        .container()
        .ensure_container_exists_locked(&workspace, &guard)
        .await?;
    let graph_snapshot_id =
        tokio::task::spawn_blocking(move || save_context(FsPath::new(&root), &bytes))
            .await
            .map_err(|e| ApiError::BadRequest(e.to_string()))??;
    Ok(Json(ApiResponse::success(Prepared {
        workspace_id: workspace.id,
        graph_snapshot_id,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_uses_exact_membership_including_empty() {
        let anchor = Uuid::new_v4();
        let other = Uuid::new_v4();
        let eligible = BTreeSet::from([anchor, other]);
        let mut capture: Capture = serde_json::from_value(json!({
            "issue_ids": [],
            "origin": "filters",
            "heading": "no results",
            "relationships": [],
            "graph_revision": "1",
            "code_history_state": "ready",
            "code_history_revision": "1",
        }))
        .unwrap();
        assert!(validate_capture(&capture, &eligible).is_ok());
        capture.issue_ids.insert(anchor);
        capture.focus = Some(anchor);
        assert!(validate_capture(&capture, &eligible).is_ok());
        capture.relationships.push(Relation {
            source: anchor,
            target: other,
            kind: "related".into(),
            evidence: vec![],
        });
        assert!(validate_capture(&capture, &eligible).is_err());
        capture.issue_ids.insert(other);
        assert!(validate_capture(&capture, &eligible).is_ok());
        assert!(validate_capture(&capture, &BTreeSet::from([anchor])).is_err());
    }

    #[test]
    fn snapshots_are_reused_and_cannot_replace_earlier_questions() {
        let root = tempfile::tempdir().unwrap();
        let first = save_context(root.path(), br#"{"ids":[1]}"#).unwrap();
        let repeated = save_context(root.path(), br#"{"ids":[1]}"#).unwrap();
        let second = save_context(root.path(), br#"{"ids":[]}"#).unwrap();
        assert_eq!(first, repeated);
        assert_ne!(first, second);
        let folder = root
            .path()
            .join(services::services::graph_consultation::DIRECTORY);
        assert_eq!(
            std::fs::read(folder.join(format!("{first}.json"))).unwrap(),
            br#"{"ids":[1]}"#
        );
        assert_eq!(
            std::fs::read(folder.join(format!("{second}.json"))).unwrap(),
            br#"{"ids":[]}"#
        );
    }

    #[cfg(unix)]
    #[test]
    fn context_refuses_a_symlinked_storage_directory() {
        let root = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(external.path(), root.path().join(".lvk")).unwrap();
        assert!(save_context(root.path(), b"snapshot").is_err());
        assert_eq!(external.path().read_dir().unwrap().count(), 0);
    }
}
