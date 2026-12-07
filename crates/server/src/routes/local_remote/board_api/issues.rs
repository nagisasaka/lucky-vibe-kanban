use api_types::{ListIssuesResponse, SearchIssuesRequest};
use axum::{
    Router,
    extract::{Json, State},
    response::Json as ResponseJson,
    routing::post,
};
use deployment::Deployment;
use utils::response::ApiResponse;

use crate::{DeploymentImpl, error::ApiError};
pub(super) fn router() -> Router<DeploymentImpl> {
    Router::new()
        .merge(super::super::issue_archive::router())
        .merge(super::super::issue_delete::router())
        .route("/issues/filter", post(filter_issues))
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
