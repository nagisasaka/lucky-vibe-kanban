use api_types::ProjectStatusKind;
use sqlx::SqliteConnection;
use uuid::Uuid;

pub async fn seed_default_statuses(
    connection: &mut SqliteConnection,
    project_id: Uuid,
) -> Result<(), sqlx::Error> {
    for (kind, color, sort_order, hidden) in ProjectStatusKind::DEFAULTS {
        sqlx::query(
            "INSERT INTO local_project_statuses(id,project_id,kind,name,color,sort_order,hidden)
             VALUES (?,?,?,?,?,?,?)
             ON CONFLICT(project_id,kind) WHERE kind IS NOT NULL DO NOTHING",
        )
        .bind(Uuid::new_v4())
        .bind(project_id)
        .bind(kind)
        .bind(kind.name())
        .bind(color)
        .bind(sort_order)
        .bind(hidden)
        .execute(&mut *connection)
        .await?;
    }
    Ok(())
}
