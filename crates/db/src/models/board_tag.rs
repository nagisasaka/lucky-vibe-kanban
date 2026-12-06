//! Board classification shared by Web, stdio and remote MCP. System is only a
//! reserved label, never an execution permission or an ownership credential.
use api_types::{
    CreateBoardTagResult, CreateTagRequest, Tag, TagDefinitionRejection, TagNameCandidate,
    UpdateTagRequest,
};
use sqlx::{Row, SqliteConnection, SqlitePool, sqlite::SqliteRow};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum TagError {
    #[error("{0}")]
    Validation(&'static str),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

pub fn is_system(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case("system")
}

pub const DEFAULT_TAG_COLOR: &str = "0 84% 60%";

#[derive(Debug, thiserror::Error)]
pub enum DefinitionError {
    #[error("{}", .0.message())]
    Validation(TagDefinitionRejection),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error("Tag definition commit failed")]
    Commit(#[source] sqlx::Error),
}

pub fn definition_from_row(row: &SqliteRow) -> Result<Tag, sqlx::Error> {
    Ok(Tag {
        id: row.try_get("id")?,
        project_id: row.try_get("project_id")?,
        name: row.try_get("name")?,
        color: row.try_get("color")?,
    })
}

fn normal_name(name: &str) -> Result<&str, DefinitionError> {
    use TagDefinitionRejection::*;
    let name = name.trim();
    let rejection = if name.is_empty() {
        EmptyName
    } else if name.contains('\0') {
        NameContainsNul
    } else if name.chars().take(501).count() > 500 {
        NameTooLong
    } else if is_system(name) {
        ReservedName
    } else {
        return Ok(name);
    };
    Err(DefinitionError::Validation(rejection))
}

async fn definition_by_id(
    conn: &mut SqliteConnection,
    id: Uuid,
) -> Result<Option<Tag>, sqlx::Error> {
    sqlx::query("SELECT id, project_id, name, color FROM local_tags WHERE id = ?")
        .bind(id)
        .fetch_optional(conn)
        .await?
        .as_ref()
        .map(definition_from_row)
        .transpose()
}

pub async fn matching_definitions(
    conn: &mut SqliteConnection,
    project_id: Uuid,
    name: &str,
) -> Result<Vec<Tag>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id, project_id, name, color FROM local_tags WHERE project_id = ? ORDER BY id",
    )
    .bind(project_id)
    .fetch_all(conn)
    .await?;
    let mut matches = Vec::new();
    for row in rows {
        if row
            .try_get::<&str, _>("name")?
            .trim()
            .eq_ignore_ascii_case(name)
        {
            matches.push(definition_from_row(&row)?);
        }
    }
    Ok(matches)
}

pub async fn create_definition(
    pool: &SqlitePool,
    request: CreateTagRequest,
) -> Result<CreateBoardTagResult, DefinitionError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let result = create_definition_on(&mut tx, request).await?;
    tx.commit().await.map_err(DefinitionError::Commit)?;
    Ok(result)
}

pub async fn create_definition_on(
    conn: &mut SqliteConnection,
    request: CreateTagRequest,
) -> Result<CreateBoardTagResult, DefinitionError> {
    use TagDefinitionRejection::*;
    let name = normal_name(&request.name)?;
    let mut matches = matching_definitions(conn, request.project_id, name).await?;
    if matches.len() > 1 {
        return Err(DefinitionError::Validation(AmbiguousName {
            candidates: matches
                .into_iter()
                .map(|tag| TagNameCandidate {
                    id: tag.id,
                    name: tag.name,
                })
                .collect(),
        }));
    }
    if let Some(id) = request.id
        && let Some(existing) = definition_by_id(conn, id).await?
        && (existing.project_id != request.project_id
            || existing.name.trim() != name
            || existing.color != request.color)
    {
        return Err(DefinitionError::Validation(IdConflict));
    }
    if let Some(tag) = matches.pop() {
        return Ok(CreateBoardTagResult {
            tag,
            created: false,
        });
    }
    let project_exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?)")
            .bind(request.project_id)
            .fetch_one(&mut *conn)
            .await?;
    if !project_exists {
        return Err(DefinitionError::Validation(ProjectNotFound));
    }
    let tag = Tag {
        id: request.id.unwrap_or_else(Uuid::new_v4),
        project_id: request.project_id,
        name: name.to_owned(),
        color: request.color,
    };
    sqlx::query("INSERT INTO local_tags (id, project_id, name, color) VALUES (?, ?, ?, ?)")
        .bind(tag.id)
        .bind(tag.project_id)
        .bind(&tag.name)
        .bind(&tag.color)
        .execute(&mut *conn)
        .await?;
    Ok(CreateBoardTagResult { tag, created: true })
}

pub async fn update_definition(
    pool: &SqlitePool,
    id: Uuid,
    changes: UpdateTagRequest,
) -> Result<Tag, DefinitionError> {
    use TagDefinitionRejection::*;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let mut tag = definition_by_id(&mut tx, id)
        .await?
        .ok_or(DefinitionError::Validation(TagNotFound))?;
    if let Some(name) = changes.name {
        if is_system(&tag.name) {
            if name != tag.name {
                return Err(DefinitionError::Validation(ReservedName));
            }
        } else {
            let name = normal_name(&name)?;
            let matches = matching_definitions(&mut tx, tag.project_id, name).await?;
            if matches.iter().any(|other| other.id != id) {
                return Err(DefinitionError::Validation(NameConflict));
            }
            tag.name = name.to_owned();
        }
    }
    if let Some(color) = changes.color {
        tag.color = color;
    }
    sqlx::query("UPDATE local_tags SET name = ?, color = ? WHERE id = ?")
        .bind(&tag.name)
        .bind(&tag.color)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await.map_err(DefinitionError::Commit)?;
    Ok(tag)
}

pub async fn add(
    conn: &mut SqliteConnection,
    issue: Uuid,
    tag: Uuid,
    id: Option<Uuid>,
) -> Result<Uuid, TagError> {
    let row = sqlx::query("SELECT t.name, t.project_id AS tag_project, i.project_id AS issue_project FROM local_tags t CROSS JOIN local_issues i WHERE t.id=? AND i.id=?")
        .bind(tag).bind(issue).fetch_optional(&mut *conn).await?
        .ok_or(TagError::Validation("Issue or tag not found"))?;
    if row.try_get::<Uuid, _>("tag_project")? != row.try_get::<Uuid, _>("issue_project")? {
        return Err(TagError::Validation("Tag is not in this Issue's Project"));
    }
    if is_system(&row.try_get::<String, _>("name")?) {
        return Err(TagError::Validation("System tags are managed by LVK"));
    }
    sqlx::query("INSERT INTO local_issue_tags(id,issue_id,tag_id) VALUES(?,?,?) ON CONFLICT(issue_id,tag_id) DO NOTHING")
        .bind(id.unwrap_or_else(Uuid::new_v4)).bind(issue).bind(tag).execute(&mut *conn).await?;
    Ok(
        sqlx::query_scalar("SELECT id FROM local_issue_tags WHERE issue_id=? AND tag_id=?")
            .bind(issue)
            .bind(tag)
            .fetch_one(&mut *conn)
            .await?,
    )
}

pub async fn remove(conn: &mut SqliteConnection, relation: Uuid) -> Result<(), TagError> {
    let name: Option<String> = sqlx::query_scalar(
        "SELECT t.name FROM local_issue_tags it JOIN local_tags t ON t.id=it.tag_id WHERE it.id=?",
    )
    .bind(relation)
    .fetch_optional(&mut *conn)
    .await?;
    if name.as_deref().is_some_and(is_system) {
        return Err(TagError::Validation("System tags are managed by LVK"));
    }
    sqlx::query("DELETE FROM local_issue_tags WHERE id=?")
        .bind(relation)
        .execute(conn)
        .await?;
    Ok(())
}

/// Called only from the existing auto-generation admission transaction.
pub async fn attach_system(
    conn: &mut SqliteConnection,
    project: Uuid,
    issue: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO local_tags(id,project_id,name,color) SELECT ?,?,'system','0 0% 50%' WHERE NOT EXISTS(SELECT 1 FROM local_tags WHERE project_id=? AND name='system')")
        .bind(Uuid::new_v4()).bind(project).bind(project).execute(&mut *conn).await?;
    sqlx::query("INSERT INTO local_issue_tags(id,issue_id,tag_id) SELECT ?,i.id,t.id FROM local_issues i JOIN local_tags t ON t.project_id=i.project_id AND t.name='system' WHERE i.id=? AND i.project_id=? ORDER BY t.id LIMIT 1 ON CONFLICT(issue_id,tag_id) DO NOTHING")
        .bind(Uuid::new_v4()).bind(issue).bind(project).execute(conn).await?;
    Ok(())
}
