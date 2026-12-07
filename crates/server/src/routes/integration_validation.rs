//! Repository-owned advisory settings. Saving never runs commands or touches Git.
use axum::{
    Json,
    extract::{Path as RoutePath, State},
};
use deployment::Deployment;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use utils::response::ApiResponse;
use uuid::Uuid;

use crate::{DeploymentImpl, error::ApiError};
const MAX_BYTES: usize = 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ValidationPlan {
    commands: Vec<String>,
}

/// Shared by the editor and the admission snapshot reader: no second validation policy.
pub(crate) fn parse_commands(text: &str) -> anyhow::Result<Vec<String>> {
    let plan: ValidationPlan = serde_json::from_str(text)?;
    anyhow::ensure!(
        !plan.commands.is_empty() && plan.commands.len() <= 32,
        "Validation requires 1–32 commands"
    );
    for command in &plan.commands {
        anyhow::ensure!(
            !command.trim().is_empty() && !matches!(command.trim(), "true" | ":" | "exit 0"),
            "Empty/placeholder validation command"
        );
    }
    Ok(plan.commands)
}

#[derive(Debug, Serialize, PartialEq)]
pub struct ValidationSettings {
    pub revision: String,
    pub content: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveValidationSettings {
    pub expected_revision: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub content: Option<String>,
}

pub(crate) async fn read_settings(
    pool: &SqlitePool,
    id: Uuid,
) -> Result<ValidationSettings, ApiError> {
    let row: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT revision, content FROM repository_validation_settings WHERE repo_id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    let (revision, content) = row.unwrap_or_else(|| ("0".into(), None));
    Ok(ValidationSettings { revision, content })
}

pub(crate) async fn save_settings<'e>(
    pool: impl sqlx::Executor<'e, Database = sqlx::Sqlite>,
    id: Uuid,
    request: SaveValidationSettings,
) -> Result<ValidationSettings, ApiError> {
    if let Some(content) = &request.content {
        if content.len() > MAX_BYTES {
            return Err(ApiError::PayloadTooLarge);
        }
        parse_commands(content).map_err(|e| ApiError::BadRequest(e.to_string()))?;
    }
    let revision = Uuid::new_v4().to_string();
    // One conditional statement makes first-save and update races atomic. A cleared
    // setting keeps a revision, so stale editors cannot resurrect old content.
    let changed = if request.expected_revision == "0" {
        sqlx::query("INSERT INTO repository_validation_settings (repo_id, revision, content) VALUES (?, ?, ?) ON CONFLICT(repo_id) DO NOTHING")
            .bind(id).bind(&revision).bind(&request.content).execute(pool).await?.rows_affected()
    } else {
        sqlx::query("UPDATE repository_validation_settings SET revision = ?, content = ? WHERE repo_id = ? AND revision = ?")
            .bind(&revision).bind(&request.content).bind(id).bind(&request.expected_revision)
            .execute(pool).await?.rows_affected()
    };
    if changed != 1 {
        return Err(ApiError::Conflict(
            "Auto-merge settings changed; reload before saving".into(),
        ));
    }
    Ok(ValidationSettings {
        revision,
        content: request.content,
    })
}

pub async fn get(
    State(d): State<DeploymentImpl>,
    RoutePath(id): RoutePath<Uuid>,
) -> Result<Json<ApiResponse<ValidationSettings>>, ApiError> {
    d.repo().get_by_id(&d.db().pool, id).await?;
    Ok(Json(ApiResponse::success(
        read_settings(&d.db().pool, id).await?,
    )))
}
pub async fn save(
    State(d): State<DeploymentImpl>,
    RoutePath(id): RoutePath<Uuid>,
    Json(request): Json<SaveValidationSettings>,
) -> Result<Json<ApiResponse<ValidationSettings>>, ApiError> {
    d.repo().get_by_id(&d.db().pool, id).await?;
    Ok(Json(ApiResponse::success(
        save_settings(&d.db().pool, id, request).await?,
    )))
}
#[cfg(test)]
mod tests;
