//! Board HTTP filters and shared mechanical Issue predicates.
use api_types::{issue_search_mcp::IssueMechanicalFilters, *};
use sqlx::{QueryBuilder, Sqlite, SqlitePool};
use uuid::Uuid;

use crate::{error::ApiError, routes::local_remote};

pub(crate) async fn filter_project_issues(
    pool: &SqlitePool,
    project: Uuid,
    filters: &IssueFilters,
) -> Result<Vec<Issue>, ApiError> {
    let mut query = QueryBuilder::new("SELECT i.* FROM local_issues i WHERE i.project_id=");
    query.push_bind(project);
    if let Some(archived) = filters.archived.value() {
        query.push(" AND i.archived=").push_bind(archived);
    }
    let priority = filters
        .priority
        .as_ref()
        .map(|p| p.trim().to_ascii_lowercase());
    if let Some(p) = &priority
        && !matches!(p.as_str(), "urgent" | "high" | "medium" | "low")
    {
        return Err(ApiError::BadRequest(
            "Unknown priority. Allowed values: urgent, high, medium, low".into(),
        ));
    }
    append_mechanical_predicates(
        &mut query,
        &IssueMechanicalFilters {
            simple_id: filters.simple_id.clone(),
            status: filters.status.clone(),
            priority,
            parent_issue_id: filters.parent_issue_id,
            assignee_user_id: filters.assignee_user_id,
            tag_id: filters.tag_id,
            tag_name: filters.tag_name.clone(),
        },
    );
    let rows = query.build().fetch_all(pool).await?;
    let mut issues = rows
        .iter()
        .map(local_remote::issue_from_row)
        .collect::<Result<Vec<_>, _>>()?;
    issues.retain(|issue| {
        db::models::text_search::matches(
            filters.search.as_deref(),
            &[&issue.title, issue.description.as_deref().unwrap_or("")],
        )
    });
    Ok(issues)
}

pub(crate) fn append_mechanical_predicates(
    query: &mut QueryBuilder<Sqlite>,
    filters: &IssueMechanicalFilters,
) {
    if let Some(simple_id) = &filters.simple_id {
        query
            .push(" AND lower(i.simple_id)=")
            .push_bind(simple_id.to_ascii_lowercase());
    }
    if let Some(status) = &filters.status {
        if let Ok(id) = Uuid::parse_str(status) {
            query.push(" AND i.status_id=").push_bind(id);
        } else {
            query.push(
                " AND EXISTS(SELECT 1 FROM local_project_statuses s
                  WHERE s.id=i.status_id AND s.project_id=i.project_id AND lower(s.name)=",
            );
            query.push_bind(status.to_ascii_lowercase()).push(")");
        }
    }
    if let Some(priority) = &filters.priority {
        query
            .push(" AND coalesce(i.priority,'medium')=")
            .push_bind(priority.clone());
    }
    if let Some(parent) = filters.parent_issue_id {
        query.push(" AND i.parent_issue_id=").push_bind(parent);
    }
    if let Some(assignee) = filters.assignee_user_id {
        query.push(" AND EXISTS(SELECT 1 FROM local_issue_assignees a WHERE a.issue_id=i.id AND a.user_id=");
        query.push_bind(assignee).push(")");
    }
    if filters.tag_id.is_some() || filters.tag_name.is_some() {
        query.push(" AND EXISTS(SELECT 1 FROM local_issue_tags it WHERE it.issue_id=i.id");
        if let Some(id) = filters.tag_id {
            query.push(" AND it.tag_id=").push_bind(id);
        }
        if let Some(name) = &filters.tag_name {
            query.push(
                " AND EXISTS(SELECT 1 FROM local_tags t WHERE t.id=it.tag_id AND t.project_id=i.project_id AND lower(t.name)=",
            );
            query.push_bind(name.to_ascii_lowercase()).push(")");
        }
        query.push(")");
    }
}

pub(super) fn matches(
    i: &Issue,
    tags: &[IssueTag],
    assignees: &[IssueAssignee],
    q: &SearchIssuesRequest,
) -> bool {
    q.archived.is_none_or(|archived| i.archived == archived)
        && q.status_id.is_none_or(|id| i.status_id == id)
        && q.status_ids
            .as_ref()
            .is_none_or(|ids| ids.contains(&i.status_id))
        && q.priority.is_none_or(|p| i.priority == Some(p))
        && q.parent_issue_id
            .is_none_or(|id| i.parent_issue_id == Some(id))
        && db::models::text_search::matches(
            q.search.as_deref(),
            &[&i.title, i.description.as_deref().unwrap_or("")],
        )
        && q.simple_id
            .as_ref()
            .is_none_or(|s| i.simple_id.eq_ignore_ascii_case(s))
        && q.assignee_user_id.is_none_or(|id| {
            assignees
                .iter()
                .any(|a| a.issue_id == i.id && a.user_id == id)
        })
        && q.tag_id
            .is_none_or(|id| tags.iter().any(|t| t.issue_id == i.id && t.tag_id == id))
        && q.tag_ids.as_ref().is_none_or(|ids| {
            tags.iter()
                .any(|t| t.issue_id == i.id && ids.contains(&t.tag_id))
        })
}
