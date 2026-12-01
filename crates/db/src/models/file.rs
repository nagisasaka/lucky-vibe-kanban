use chrono::{DateTime, Utc};
use sqlx::{FromRow, SqliteConnection};
use uuid::Uuid;

#[derive(Debug, Clone, Copy)]
pub enum AttachmentOwner {
    Issue(Uuid),
    Workspace(Uuid),
}

impl AttachmentOwner {
    pub fn ids(self) -> (Option<Uuid>, Option<Uuid>) {
        match self {
            Self::Issue(id) => (Some(id), None),
            Self::Workspace(id) => (None, Some(id)),
        }
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct File {
    pub id: Uuid,
    pub issue_id: Option<Uuid>,
    pub workspace_id: Option<Uuid>,
    pub file_path: String,
    pub original_name: String,
    pub mime_type: Option<String>,
    pub size_bytes: i64,
    pub hash: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub deleted_at: Option<DateTime<Utc>>,
    #[sqlx(default)]
    pub deletion_pending: bool,
    pub sequence: i64,
}

impl File {
    pub fn owner(&self) -> AttachmentOwner {
        match (self.issue_id, self.workspace_id) {
            (Some(id), None) => AttachmentOwner::Issue(id),
            (None, Some(id)) => AttachmentOwner::Workspace(id),
            _ => unreachable!("attachment owner is constrained by SQLite"),
        }
    }

    pub async fn find_by_workspace_id(
        conn: &mut SqliteConnection,
        workspace_id: Uuid,
    ) -> Result<Vec<Self>, sqlx::Error> {
        sqlx::query_as(
            "SELECT a.* FROM attachments a
             WHERE a.deleted_at IS NULL AND (a.workspace_id = ?1 OR a.issue_id = (
                SELECT l.issue_id FROM local_workspace_links l
                JOIN local_issues i ON i.id=l.issue_id AND i.project_id=l.project_id
                WHERE l.workspace_id = ?1
             ))
             ORDER BY a.sequence",
        )
        .bind(workspace_id)
        .fetch_all(conn)
        .await
    }
}
