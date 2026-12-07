use api_types::*;
use axum::Router;
use uuid::Uuid;

use crate::DeploymentImpl;
pub(crate) mod issue_filter;
mod issues;
pub mod pull_requests;

pub fn router() -> Router<DeploymentImpl> {
    Router::new()
        .merge(issues::router())
        .merge(pull_requests::router())
}

fn search(
    mut issues: Vec<Issue>,
    tags: &[IssueTag],
    assignees: &[IssueAssignee],
    status_order: &std::collections::HashMap<Uuid, i32>,
    q: &SearchIssuesRequest,
) -> ListIssuesResponse {
    issues.retain(|i| issue_filter::matches(i, tags, assignees, q));
    let rank = |p| match p {
        Some(IssuePriority::Urgent) => 0,
        Some(IssuePriority::High) => 1,
        Some(IssuePriority::Medium) => 2,
        Some(IssuePriority::Low) => 3,
        None => 4,
    };
    issues.sort_by(|a, b| {
        let order = match q.sort_field.unwrap_or(IssueSortField::SortOrder) {
            IssueSortField::SortOrder => status_order
                .get(&a.status_id)
                .unwrap_or(&i32::MAX)
                .cmp(status_order.get(&b.status_id).unwrap_or(&i32::MAX))
                .then(a.sort_order.total_cmp(&b.sort_order)),
            IssueSortField::Priority => rank(a.priority).cmp(&rank(b.priority)),
            IssueSortField::CreatedAt => a.created_at.cmp(&b.created_at),
            IssueSortField::UpdatedAt => a.updated_at.cmp(&b.updated_at),
            IssueSortField::Title => a.title.cmp(&b.title),
        };
        let order = if q.sort_direction == Some(SortDirection::Desc) {
            order.reverse()
        } else {
            order
        };
        order.then(a.issue_number.cmp(&b.issue_number))
    });
    let total_count = issues.len();
    let offset = q.offset.unwrap_or(0).max(0) as usize;
    let limit = q
        .limit
        .map(|n| n.max(0) as usize)
        .unwrap_or_else(|| total_count.saturating_sub(offset));
    ListIssuesResponse {
        issues: issues.into_iter().skip(offset).take(limit).collect(),
        total_count,
        limit,
        offset,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn issue(number: u128, title: &str, order: f64) -> Issue {
        serde_json::from_value(serde_json::json!({
            "id": Uuid::from_u128(number), "project_id": Uuid::from_u128(10),
            "status_id": Uuid::from_u128(20), "issue_number": number as i32,
            "simple_id": format!("LOCAL-{number}"), "title": title,
            "description": "Searchable description", "priority": "high", "sort_order": order,
            "extension_metadata": {}, "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z"
        })).unwrap()
    }
    fn query() -> SearchIssuesRequest {
        serde_json::from_value(serde_json::json!({"project_id": Uuid::from_u128(10)})).unwrap()
    }
    #[test]
    fn search_filters_before_pagination_and_preserves_total_count() {
        let mut q = query();
        q.search = Some("SEARCHABLE".into());
        q.sort_field = Some(IssueSortField::Title);
        q.limit = Some(1);
        q.offset = Some(1);
        let result = search(
            vec![
                issue(1, "Zulu", 0.0),
                issue(2, "Alpha", 1.0),
                issue(3, "Bravo", 2.0),
            ],
            &[],
            &[],
            &Default::default(),
            &q,
        );
        assert_eq!(result.total_count, 3);
        assert_eq!(result.issues[0].title, "Bravo");
        assert_eq!(result.limit, 1);
        assert_eq!(result.offset, 1);
        q.simple_id = Some("local-1".into());
        q.offset = Some(0);
        assert_eq!(
            search(
                vec![issue(1, "Zulu", 0.0), issue(2, "Alpha", 1.0)],
                &[],
                &[],
                &Default::default(),
                &q
            )
            .total_count,
            1
        );
    }
    #[test]
    fn search_orders_by_column_then_card_and_honours_zero_limit() {
        let mut first_column = issue(1, "First", 99.0);
        first_column.status_id = Uuid::from_u128(21);
        let second_column = issue(2, "Second", 0.0);
        let order = [(first_column.status_id, 0), (second_column.status_id, 1)]
            .into_iter()
            .collect();
        let mut q = query();
        let rows = vec![second_column, first_column];
        let result = search(rows.clone(), &[], &[], &order, &q);
        assert_eq!(result.issues[0].title, "First");
        assert_eq!(result.limit, 2);
        q.limit = Some(0);
        let result = search(rows, &[], &[], &order, &q);
        assert!(result.issues.is_empty());
        assert_eq!(result.total_count, 2);
    }

    #[test]
    fn archive_filter_is_explicit_and_does_not_apply_ui_hidden_status_rules() {
        let active = issue(1, "Active", 0.0);
        let mut archived = issue(2, "Archived", 1.0);
        archived.archived = true;
        let rows = vec![active, archived];
        let mut q = query();
        assert_eq!(
            search(rows.clone(), &[], &[], &Default::default(), &q).total_count,
            2
        );
        q.archived = Some(true);
        assert_eq!(
            search(rows.clone(), &[], &[], &Default::default(), &q).issues[0].title,
            "Archived"
        );
        q.archived = Some(false);
        assert_eq!(
            search(rows, &[], &[], &Default::default(), &q).issues[0].title,
            "Active"
        );
    }
    #[test]
    fn search_combines_tag_assignee_and_status_filters() {
        let mut q = query();
        q.tag_id = Some(Uuid::from_u128(30));
        q.assignee_user_id = Some(Uuid::from_u128(1));
        let tags = vec![IssueTag {
            id: Uuid::new_v4(),
            issue_id: Uuid::from_u128(2),
            tag_id: Uuid::from_u128(30),
        }];
        let assignees = vec![IssueAssignee {
            id: Uuid::new_v4(),
            issue_id: Uuid::from_u128(2),
            user_id: Uuid::from_u128(1),
            assigned_at: chrono::Utc::now(),
        }];
        let rows = vec![issue(1, "A", 0.0), issue(2, "B", 1.0)];
        assert_eq!(
            search(rows.clone(), &tags, &assignees, &Default::default(), &q).issues[0].id,
            Uuid::from_u128(2)
        );
        q.status_id = Some(Uuid::from_u128(999));
        assert_eq!(
            search(rows, &tags, &assignees, &Default::default(), &q).total_count,
            0
        );
    }
}
