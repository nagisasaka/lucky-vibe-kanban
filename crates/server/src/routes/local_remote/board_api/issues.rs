use api_types::{
    Issue, ListIssuesQuery, ListIssuesResponse, MutationResponse, SearchIssuesRequest,
    UpdateIssueRequest,
};
use axum::{
    Router,
    extract::{Json, Path, Query, State},
    response::Json as ResponseJson,
    routing::{get, post},
};
use deployment::Deployment;
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{DeploymentImpl, error::ApiError};

pub(super) fn router() -> Router<DeploymentImpl> {
    Router::new()
        .merge(super::super::issue_archive::router())
        .merge(super::super::issue_delete::router())
        .route("/issues", get(list_issues).post(create_issue))
        .route("/issues/search", post(search_issues))
        .route("/issues/filter", post(filter_issues))
        .route(
            "/issues/{issue_id}",
            get(get_issue).patch(update_issue).delete(delete_issue),
        )
}

async fn list_issues(
    State(deployment): State<DeploymentImpl>,
    Query(query): Query<ListIssuesQuery>,
) -> Result<ResponseJson<ApiResponse<ListIssuesResponse>>, ApiError> {
    let client = super::Store::new(&deployment);
    let mut response = client.list_issues(query.project_id).await?;
    if let Some(archived) = query.archived {
        response.issues.retain(|issue| issue.archived == archived);
        response.total_count = response.issues.len();
        response.limit = response.total_count;
    }
    Ok(ResponseJson(ApiResponse::success(response)))
}

async fn search_issues(
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<SearchIssuesRequest>,
) -> Result<ResponseJson<ApiResponse<ListIssuesResponse>>, ApiError> {
    let client = super::Store::new(&deployment);
    let response = client.search_issues(&request).await?;
    Ok(ResponseJson(ApiResponse::success(response)))
}

async fn get_issue(
    State(deployment): State<DeploymentImpl>,
    Path(issue_id): Path<Uuid>,
) -> Result<ResponseJson<ApiResponse<Issue>>, ApiError> {
    let client = super::Store::new(&deployment);
    let response = client.get_issue(issue_id).await?;
    Ok(ResponseJson(ApiResponse::success(response)))
}

async fn create_issue(
    State(deployment): State<DeploymentImpl>,
    Json(super::super::BoardCreateIssue { request, .. }): Json<super::super::BoardCreateIssue>,
) -> Result<ResponseJson<ApiResponse<MutationResponse<Issue>>>, ApiError> {
    let client = super::Store::new(&deployment);
    let response = client.create_issue(&request).await?;
    Ok(ResponseJson(ApiResponse::success(response)))
}

async fn update_issue(
    State(deployment): State<DeploymentImpl>,
    Path(issue_id): Path<Uuid>,
    Json(request): Json<UpdateIssueRequest>,
) -> Result<ResponseJson<ApiResponse<MutationResponse<Issue>>>, ApiError> {
    let client = super::Store::new(&deployment);
    let response = client.update_issue(issue_id, &request).await?;
    Ok(ResponseJson(ApiResponse::success(response)))
}

async fn delete_issue(
    State(deployment): State<DeploymentImpl>,
    Path(issue_id): Path<Uuid>,
) -> Result<ResponseJson<ApiResponse<()>>, ApiError> {
    let client = super::Store::new(&deployment);
    client.delete_issue(issue_id).await?;
    Ok(ResponseJson(ApiResponse::success(())))
}

async fn filter_issues(
    State(deployment): State<DeploymentImpl>,
    Json(request): Json<api_types::FilterIssuesRequest>,
) -> Result<ResponseJson<ApiResponse<ListIssuesResponse>>, ApiError> {
    let pool = &deployment.db().pool;
    let issues =
        super::issue_filter::filter_project_issues(pool, request.project_id, &request.filters)
            .await?;
    let statuses = super::super::list_project_statuses(pool, request.project_id).await?;
    let order = statuses.into_iter().map(|s| (s.id, s.sort_order)).collect();
    let mut q: SearchIssuesRequest =
        serde_json::from_value(serde_json::json!({"project_id":request.project_id}))
            .expect("empty search");
    q.sort_field = request.sort_field;
    q.sort_direction = request.sort_direction;
    q.limit = request.limit;
    q.offset = request.offset;
    Ok(ResponseJson(ApiResponse::success(super::search(
        issues,
        &[],
        &[],
        &order,
        &q,
    ))))
}
