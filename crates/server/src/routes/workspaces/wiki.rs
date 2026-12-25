use axum::{
    Extension, Router,
    extract::{Query, State},
    response::Json as ResponseJson,
    routing::get,
};
use db::models::{workspace::Workspace, workspace_repo::WorkspaceRepo};
use deployment::Deployment;
use serde::{Deserialize, Serialize};
use services::services::wiki::WikiSnapshot;
use ts_rs::TS;
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{DeploymentImpl, error::ApiError, routes::openwiki::canonical_snapshot};

const MAX_SOURCE_LINKS: usize = 500;

#[derive(Debug, Deserialize)]
pub struct WikiRepoQuery {
    pub repo_id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct WorkspaceWikiSnapshot {
    pub workspace_id: Uuid,
    pub repo_id: Uuid,
    pub repo_name: String,
    pub repo_display_name: String,
    pub source: WikiSnapshotSource,
    pub wiki: WikiSnapshot,
    pub source_links: Vec<WikiSourceLink>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct WikiSourceLink {
    pub source: String,
    pub project_id: Uuid,
    pub issue_id: Uuid,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(rename_all = "snake_case")]
pub enum WikiSnapshotSource {
    CurrentWorkspace,
    MainRepository,
}

pub fn router() -> Router<DeploymentImpl> {
    Router::new().route("/", get(get_snapshot))
}

async fn resolve_source_links(
    deployment: &DeploymentImpl,
    wiki: &WikiSnapshot,
) -> Result<Vec<WikiSourceLink>, ApiError> {
    let mut sources = wiki
        .pages
        .iter()
        .filter_map(|page| page.metadata.as_ref())
        .flat_map(|metadata| metadata.sources.iter())
        .cloned()
        .collect::<Vec<_>>();
    sources.sort();
    sources.dedup();
    sources.truncate(MAX_SOURCE_LINKS);
    let mut links = Vec::new();
    for source in sources {
        let row = sqlx::query_as::<_, (Uuid, Uuid)>(
            "SELECT project_id, id FROM local_issues WHERE simple_id = ? LIMIT 1",
        )
        .bind(&source)
        .fetch_optional(&deployment.db().pool)
        .await?;
        if let Some((project_id, issue_id)) = row {
            links.push(WikiSourceLink {
                source,
                project_id,
                issue_id,
            });
        }
    }
    Ok(links)
}

pub async fn get_snapshot(
    Extension(workspace): Extension<Workspace>,
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<WikiRepoQuery>,
) -> Result<ResponseJson<ApiResponse<WorkspaceWikiSnapshot>>, ApiError> {
    if workspace.is_direct_folder() {
        return Err(ApiError::BadRequest(
            "Direct folders do not have LVK repository Wiki management".into(),
        ));
    }
    let repo =
        WorkspaceRepo::find_repo_for_workspace(&deployment.db().pool, workspace.id, query.repo_id)
            .await?
            .ok_or_else(|| {
                ApiError::BadRequest("Repository is not part of this workspace".into())
            })?;
    let wiki = canonical_snapshot(&deployment, repo.id).await?;
    let source_links = resolve_source_links(&deployment, &wiki).await?;
    Ok(ResponseJson(ApiResponse::success(WorkspaceWikiSnapshot {
        workspace_id: workspace.id,
        repo_id: repo.id,
        repo_name: repo.name,
        repo_display_name: repo.display_name,
        source: WikiSnapshotSource::MainRepository,
        wiki,
        source_links,
    })))
}
