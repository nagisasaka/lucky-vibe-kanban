//! Compare the current public specification inside one writer transaction.
//! Past versions, acceptance results, sorting and metadata are not part of it.
use db::domain_events::{Detail, Event, Issue, capture, enabled, issue, publish};
use sqlx::{Sqlite, SqliteConnection, SqlitePool, Transaction};
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct Snapshot {
    title: String,
    priority: String,
    target_date: Option<String>,
    parent_issue_id: Option<Uuid>,
    description: Option<String>,
    acceptance_criteria: Option<String>,
    status_id: Uuid,
}

async fn snapshot(conn: &mut SqliteConnection, id: Uuid) -> Option<Snapshot> {
    capture(
        sqlx::query_as(
            "SELECT i.title,COALESCE(i.priority,'medium') AS priority,
        i.target_date,i.parent_issue_id,v.description,v.acceptance_criteria,i.status_id
        FROM local_issues i JOIN issue_versions v ON v.id=i.current_version_id AND v.issue_id=i.id
        WHERE i.id=?",
        )
        .bind(id)
        .fetch_optional(conn)
        .await,
    )
}

pub(crate) struct Edit(Uuid, Option<Snapshot>);

impl Edit {
    pub(crate) async fn begin(pool: &SqlitePool, conn: &mut SqliteConnection, id: Uuid) -> Self {
        Self(
            id,
            if enabled(pool) {
                snapshot(conn, id).await
            } else {
                None
            },
        )
    }

    pub(crate) async fn commit(
        self,
        pool: &SqlitePool,
        mut tx: Transaction<'static, Sqlite>,
        search: bool,
    ) -> sqlx::Result<()> {
        let mut events = Vec::new();
        if let Some(old) = self.1
            && let Some(current) = snapshot(&mut tx, self.0).await
        {
            let fields = [
                ("title", old.title != current.title),
                ("priority", old.priority != current.priority),
                ("target_date", old.target_date != current.target_date),
                (
                    "parent_issue_id",
                    old.parent_issue_id != current.parent_issue_id,
                ),
                ("description", old.description != current.description),
                (
                    "acceptance_criteria",
                    old.acceptance_criteria != current.acceptance_criteria,
                ),
            ];
            let changed_fields: Vec<_> = fields
                .into_iter()
                .filter(|(_, changed)| *changed)
                .map(|(name, _)| name.into())
                .collect();
            if (!changed_fields.is_empty() || old.status_id != current.status_id)
                && let Some(item) = capture(issue(&mut tx, self.0).await)
            {
                if !changed_fields.is_empty() {
                    events.push(Event::for_issue(
                        item.clone(),
                        Detail::IssueUpdated { changed_fields },
                    ));
                }
                if old.status_id != current.status_id {
                    events.push(Event::for_issue(
                        item,
                        Detail::IssueStatusChanged {
                            previous_status_id: old.status_id,
                        },
                    ));
                }
            }
        }
        if search {
            db::issue_search::commit(tx, pool).await?;
        } else {
            tx.commit().await?;
        }
        publish(pool, events).await;
        Ok(())
    }
}

pub(crate) async fn added(
    pool: &SqlitePool,
    mut tx: Transaction<'static, Sqlite>,
    id: Uuid,
    comment: Option<Uuid>,
) -> sqlx::Result<()> {
    let detail = match comment {
        Some(comment_id) => Detail::IssueCommentAdded { comment_id },
        None => Detail::IssueCreated,
    };
    let events = db::domain_events::for_issue(pool, &mut tx, id, [detail]).await;
    db::issue_search::commit(tx, pool).await?;
    publish(pool, events).await;
    Ok(())
}

// Deleting an Issue clears the parent field of any surviving children by FK.
pub(crate) async fn children(
    pool: &SqlitePool,
    conn: &mut SqliteConnection,
    id: Uuid,
) -> Vec<Issue> {
    if !enabled(pool) {
        return vec![];
    }
    capture(
        sqlx::query_as(
            "SELECT i.project_id,i.id AS issue_id,i.simple_id,i.status_id,
        COALESCE(s.kind,'custom') AS status,i.archived,i.title FROM local_issues i
        JOIN local_project_statuses s ON s.id=i.status_id WHERE i.parent_issue_id=?",
        )
        .bind(id)
        .fetch_all(conn)
        .await,
    )
}

pub(crate) async fn orphaned(pool: &SqlitePool, children: Vec<Issue>) {
    publish(
        pool,
        children
            .into_iter()
            .map(|i| {
                Event::for_issue(
                    i,
                    Detail::IssueUpdated {
                        changed_fields: vec!["parent_issue_id".into()],
                    },
                )
            })
            .collect(),
    )
    .await
}
