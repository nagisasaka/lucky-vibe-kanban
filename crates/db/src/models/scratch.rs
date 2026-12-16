use chrono::{DateTime, Utc};
use executors::profile::ExecutorConfig;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqlitePool};
use strum_macros::{Display, EnumDiscriminants, EnumString};
use thiserror::Error;
use ts_rs::TS;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum ScratchError {
    #[error(transparent)]
    Serde(#[from] serde_json::Error),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error("Scratch type mismatch: expected '{expected}' but got '{actual}'")]
    TypeMismatch { expected: String, actual: String },
}

/// Data for a draft follow-up scratch
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DraftFollowUpData {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub graph_snapshot_id: Option<String>,
    pub message: String,
    #[serde(alias = "executor_profile_id", alias = "config")]
    pub executor_config: ExecutorConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_skills: Option<Vec<executors::actions::SelectedSkill>>,
}

/// Data for workspace notes scratch
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct WorkspaceNotesData {
    pub content: String,
}

/// Workspace-specific panel state
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct WorkspacePanelStateData {
    pub right_main_panel_mode: Option<String>,
    pub is_left_main_panel_visible: bool,
}

/// Workspace sidebar PR filter state
#[derive(Debug, Clone, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "snake_case")]
pub enum WorkspacePrFilterData {
    #[default]
    All,
    HasPr,
    NoPr,
}

/// Workspace sidebar sort field
#[derive(Debug, Clone, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceSortByData {
    #[default]
    UpdatedAt,
    CreatedAt,
}

/// Workspace sidebar sort order
#[derive(Debug, Clone, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceSortOrderData {
    Asc,
    #[default]
    Desc,
}

/// Workspace sidebar filter state
#[derive(Debug, Clone, Serialize, Deserialize, TS, Default)]
pub struct WorkspaceFilterStateData {
    #[serde(default)]
    pub project_ids: Vec<String>,
    #[serde(default)]
    pub pr_filter: WorkspacePrFilterData,
}

/// Workspace sidebar sort state
#[derive(Debug, Clone, Serialize, Deserialize, TS, Default)]
pub struct WorkspaceSortStateData {
    #[serde(default)]
    pub sort_by: WorkspaceSortByData,
    #[serde(default)]
    pub sort_order: WorkspaceSortOrderData,
}

/// Data for UI preferences scratch (global preferences stored per-user or per-device)
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct UiPreferencesData {
    /// Omission during an update preserves the Pet selection. Explicit null clears it.
    #[serde(
        default,
        deserialize_with = "deserialize_explicit_pet_preferences",
        skip_serializing_if = "Option::is_none"
    )]
    #[ts(optional, type = "JsonValue")]
    pub pet_preferences: Option<Box<serde_json::Value>>,
    /// Preferred repo actions per repo
    #[serde(default)]
    pub repo_actions: std::collections::HashMap<String, String>,
    /// Expanded/collapsed state for UI sections
    #[serde(default)]
    pub expanded: std::collections::HashMap<String, bool>,
    /// Context bar position
    #[serde(default)]
    pub context_bar_position: Option<String>,
    /// Pane sizes
    #[serde(default)]
    pub pane_sizes: std::collections::HashMap<String, serde_json::Value>,
    /// Collapsed paths per workspace in file tree
    #[serde(default)]
    pub collapsed_paths: std::collections::HashMap<String, Vec<String>>,
    /// Preferred file-search repo
    #[serde(default)]
    pub file_search_repo_id: Option<String>,
    /// Global left sidebar visibility
    #[serde(default)]
    pub is_left_sidebar_visible: Option<bool>,
    /// Global right sidebar visibility
    #[serde(default)]
    pub is_right_sidebar_visible: Option<bool>,
    /// Global terminal visibility
    #[serde(default)]
    pub is_terminal_visible: Option<bool>,
    /// Workspace-specific panel states
    #[serde(default)]
    pub workspace_panel_states: std::collections::HashMap<String, WorkspacePanelStateData>,
    /// Workspace sidebar filter preferences
    #[serde(default)]
    pub workspace_filters: WorkspaceFilterStateData,
    /// Workspace sidebar sort preferences
    #[serde(default)]
    pub workspace_sort: WorkspaceSortStateData,
    /// Last selected project ID
    #[serde(default)]
    pub selected_project_id: Option<String>,
    /// Default setting for creating a draft workspace from new issues
    #[serde(default)]
    pub create_draft_workspace_by_default: Option<bool>,
    /// Kanban project view selections (active view per project)
    #[serde(default)]
    pub kanban_project_view_selections: std::collections::HashMap<String, serde_json::Value>,
    /// Kanban project view preferences (filters, toggles per project per view)
    #[serde(default)]
    pub kanban_project_view_preferences: std::collections::HashMap<String, serde_json::Value>,
}

fn deserialize_explicit_pet_preferences<'de, D>(
    deserializer: D,
) -> Result<Option<Box<serde_json::Value>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Box::deserialize(deserializer).map(Some)
}

/// Linked issue data for draft workspace scratch
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DraftWorkspaceLinkedIssue {
    pub issue_id: String,
    pub simple_id: String,
    pub title: String,
    pub remote_project_id: String,
}

/// Data for a draft workspace scratch (new workspace creation)
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DraftWorkspaceData {
    pub message: String,
    /// Older drafts omit this field and may contain either kind of input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub issue_prefill: Option<bool>,
    #[serde(default)]
    pub repos: Vec<DraftWorkspaceRepo>,
    #[serde(default)]
    pub directory_path: Option<String>,
    #[serde(default, alias = "selected_profile", alias = "config")]
    pub executor_config: Option<ExecutorConfig>,
    #[serde(default)]
    pub linked_issue: Option<DraftWorkspaceLinkedIssue>,
}

/// Repository entry in a draft workspace
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DraftWorkspaceRepo {
    pub repo_id: Uuid,
    pub target_branch: String,
}

/// Local repository preset for future Workspaces. Legacy branch strings remain
/// wire-compatible; base branches are selected and owned by each Workspace.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ProjectRepoDefaultsData {
    #[serde(default)]
    pub repos: Vec<DraftWorkspaceRepo>,
    #[serde(default)]
    pub directory_path: Option<String>,
}

/// Data for a draft issue scratch (issue creation on kanban board)
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DraftIssueData {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    pub status_id: String,
    /// Stored as the string value of IssuePriority (e.g. "urgent", "high", "medium", "low")
    #[serde(default)]
    pub priority: Option<String>,
    #[serde(default)]
    pub assignee_ids: Vec<String>,
    #[serde(default)]
    pub tag_ids: Vec<String>,
    #[serde(default)]
    pub create_draft_workspace: bool,
    /// The project this draft belongs to
    pub project_id: String,
    /// Parent issue ID if creating a sub-issue
    #[serde(default)]
    pub parent_issue_id: Option<String>,
}

/// The payload of a scratch, tagged by type. The type is part of the composite primary key.
/// Data is stored as markdown string.
#[derive(Debug, Clone, Serialize, Deserialize, TS, EnumDiscriminants)]
#[serde(tag = "type", content = "data", rename_all = "SCREAMING_SNAKE_CASE")]
#[strum_discriminants(name(ScratchType))]
#[strum_discriminants(derive(Display, EnumString, Serialize, Deserialize, TS))]
#[strum_discriminants(ts(use_ts_enum))]
#[strum_discriminants(serde(rename_all = "SCREAMING_SNAKE_CASE"))]
#[strum_discriminants(strum(serialize_all = "SCREAMING_SNAKE_CASE"))]
pub enum ScratchPayload {
    DraftTask(String),
    DraftFollowUp(DraftFollowUpData),
    DraftWorkspace(DraftWorkspaceData),
    DraftIssue(DraftIssueData),
    WorkspaceNotes(WorkspaceNotesData),
    UiPreferences(UiPreferencesData),
    ProjectRepoDefaults(ProjectRepoDefaultsData),
}

impl ScratchPayload {
    /// Returns the scratch type for this payload
    pub fn scratch_type(&self) -> ScratchType {
        ScratchType::from(self)
    }

    /// Validates that the payload type matches the expected type
    pub fn validate_type(&self, expected: ScratchType) -> Result<(), ScratchError> {
        let actual = self.scratch_type();
        if actual != expected {
            return Err(ScratchError::TypeMismatch {
                expected: expected.to_string(),
                actual: actual.to_string(),
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, FromRow)]
struct ScratchRow {
    pub id: Uuid,
    pub scratch_type: String,
    pub payload: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct Scratch {
    pub id: Uuid,
    pub payload: ScratchPayload,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Scratch {
    /// Returns the scratch type derived from the payload
    pub fn scratch_type(&self) -> ScratchType {
        self.payload.scratch_type()
    }
}

#[cfg(test)]
mod tests {
    use super::{ProjectRepoDefaultsData, ScratchPayload};

    #[test]
    fn project_workspace_defaults_read_legacy_git_payloads() {
        let payload: ScratchPayload = serde_json::from_str(
            r#"{
                "type": "PROJECT_REPO_DEFAULTS",
                "data": {
                    "repos": [{
                        "repo_id": "00000000-0000-0000-0000-000000000001",
                        "target_branch": "main"
                    }]
                }
            }"#,
        )
        .expect("legacy project repository defaults should deserialize");

        let ScratchPayload::ProjectRepoDefaults(data) = payload else {
            panic!("expected project repository defaults payload");
        };
        assert_eq!(data.repos.len(), 1);
        assert_eq!(data.repos[0].target_branch, "main");
        assert_eq!(data.directory_path, None);
    }

    #[test]
    fn project_workspace_defaults_allow_directory_only_payloads() {
        let data: ProjectRepoDefaultsData = serde_json::from_str(
            r#"{
                "directory_path": "F:\\notes"
            }"#,
        )
        .expect("directory-only project defaults should deserialize");

        assert!(data.repos.is_empty());
        assert_eq!(data.directory_path.as_deref(), Some(r"F:\notes"));
    }
}

impl TryFrom<ScratchRow> for Scratch {
    type Error = ScratchError;
    fn try_from(r: ScratchRow) -> Result<Self, ScratchError> {
        let payload: ScratchPayload = serde_json::from_str(&r.payload)?;
        payload.validate_type(r.scratch_type.parse().map_err(|_| {
            ScratchError::TypeMismatch {
                expected: r.scratch_type.clone(),
                actual: payload.scratch_type().to_string(),
            }
        })?)?;
        Ok(Scratch {
            id: r.id,
            payload,
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
    }
}

/// Request body for creating a scratch (id comes from URL path, type from payload)
#[derive(Debug, Serialize, Deserialize, TS)]
pub struct CreateScratch {
    pub payload: ScratchPayload,
}

/// Request body for updating a scratch
#[derive(Debug, Serialize, Deserialize, TS)]
pub struct UpdateScratch {
    pub payload: ScratchPayload,
}

/// Conditional acknowledgement of a submitted draft. Omitting the condition
/// preserves the existing explicit-delete API for other scratch consumers.
#[derive(Debug, Default, Deserialize, TS)]
pub struct DeleteScratch {
    pub expected_payload: Option<ScratchPayload>,
}

#[cfg(test)]
mod acknowledgement_tests {
    use super::*;

    #[tokio::test]
    async fn delayed_acknowledgement_preserves_newer_draft_and_other_identity() {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::query("CREATE TABLE scratch (id BLOB, scratch_type TEXT, payload TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        let id = Uuid::new_v4();
        let other = Uuid::new_v4();
        let payload = |text: &str| {
            ScratchPayload::DraftFollowUp(DraftFollowUpData {
                graph_snapshot_id: None,
                message: text.into(),
                executor_config: ExecutorConfig::new(executors::executors::BaseCodingAgent::Codex),
                selected_skills: None,
            })
        };
        let old = payload("submitted");
        let newer = payload("typed while sending");
        for (key, value) in [(id, &newer), (other, &old)] {
            sqlx::query("INSERT INTO scratch VALUES (?, ?, ?)")
                .bind(key)
                .bind(ScratchType::DraftFollowUp.to_string())
                .bind(serde_json::to_string(value).unwrap())
                .execute(&pool)
                .await
                .unwrap();
        }
        assert_eq!(
            Scratch::delete_if_unchanged(&pool, id, &ScratchType::DraftFollowUp, &old)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            Scratch::delete_if_unchanged(&pool, id, &ScratchType::DraftFollowUp, &newer)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            Scratch::delete_if_unchanged(&pool, id, &ScratchType::DraftFollowUp, &newer)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM scratch WHERE id = ?")
                .bind(other)
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
    }
}

impl Scratch {
    pub async fn create(
        pool: &SqlitePool,
        id: Uuid,
        data: &CreateScratch,
    ) -> Result<Self, ScratchError> {
        let mut tx = pool.begin().await?;
        let scratch_type_str = data.payload.scratch_type().to_string();
        let payload_str = serde_json::to_string(&data.payload)?;

        let row = sqlx::query_as!(
            ScratchRow,
            r#"
            INSERT INTO scratch (id, scratch_type, payload)
            VALUES ($1, $2, $3)
            RETURNING
                id              as "id!: Uuid",
                scratch_type,
                payload,
                created_at      as "created_at!: DateTime<Utc>",
                updated_at      as "updated_at!: DateTime<Utc>"
            "#,
            id,
            scratch_type_str,
            payload_str,
        )
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .next()
        .ok_or(sqlx::Error::RowNotFound)?;

        crate::ui_changes::commit(tx, pool, crate::ui_changes::UiChange::Scratch).await?;
        Scratch::try_from(row)
    }

    pub async fn find_by_id(
        pool: &SqlitePool,
        id: Uuid,
        scratch_type: &ScratchType,
    ) -> Result<Option<Self>, ScratchError> {
        let scratch_type_str = scratch_type.to_string();
        let row = sqlx::query_as!(
            ScratchRow,
            r#"
            SELECT
                id              as "id!: Uuid",
                scratch_type,
                payload,
                created_at      as "created_at!: DateTime<Utc>",
                updated_at      as "updated_at!: DateTime<Utc>"
            FROM scratch
            WHERE id = $1 AND scratch_type = $2
            "#,
            id,
            scratch_type_str,
        )
        .fetch_optional(pool)
        .await?;

        let scratch = row.map(Scratch::try_from).transpose()?;
        Ok(scratch)
    }

    pub async fn find_all(pool: &SqlitePool) -> Result<Vec<Self>, ScratchError> {
        let rows = sqlx::query_as!(
            ScratchRow,
            r#"
            SELECT
                id              as "id!: Uuid",
                scratch_type,
                payload,
                created_at      as "created_at!: DateTime<Utc>",
                updated_at      as "updated_at!: DateTime<Utc>"
            FROM scratch
            ORDER BY created_at DESC
            "#
        )
        .fetch_all(pool)
        .await?;

        let scratches = rows
            .into_iter()
            .filter_map(|row| Scratch::try_from(row).ok())
            .collect();

        Ok(scratches)
    }

    /// Upsert a scratch record - creates if not exists, updates if exists.
    pub async fn update(
        pool: &SqlitePool,
        id: Uuid,
        scratch_type: &ScratchType,
        data: &UpdateScratch,
    ) -> Result<Self, ScratchError> {
        let mut tx = pool.begin().await?;
        let payload_str = serde_json::to_string(&data.payload)?;
        let scratch_type_str = scratch_type.to_string();

        // Preserve Pet changes independently of generic UI autosaves from other tabs.
        let row = sqlx::query_as!(
            ScratchRow,
            r#"
            INSERT INTO scratch (id, scratch_type, payload)
            VALUES ($1, $2, $3)
            ON CONFLICT(id, scratch_type) DO UPDATE SET
                payload = CASE
                    WHEN excluded.scratch_type = 'UI_PREFERENCES'
                        AND json_type(excluded.payload, '$.data.pet_preferences') IS NULL
                        AND json_valid(scratch.payload)
                        AND json_type(scratch.payload, '$.data.pet_preferences') IS NOT NULL
                    THEN json_set(excluded.payload, '$.data.pet_preferences',
                        scratch.payload -> '$.data.pet_preferences')
                    ELSE excluded.payload
                END,
                updated_at = datetime('now', 'subsec')
            RETURNING
                id              as "id!: Uuid",
                scratch_type,
                payload,
                created_at      as "created_at!: DateTime<Utc>",
                updated_at      as "updated_at!: DateTime<Utc>"
            "#,
            id,
            scratch_type_str,
            payload_str,
        )
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .next()
        .ok_or(sqlx::Error::RowNotFound)?;

        crate::ui_changes::commit(tx, pool, crate::ui_changes::UiChange::Scratch).await?;
        Scratch::try_from(row)
    }

    pub async fn delete_if_unchanged(
        pool: &SqlitePool,
        id: Uuid,
        scratch_type: &ScratchType,
        expected: &ScratchPayload,
    ) -> Result<u64, ScratchError> {
        let mut tx = pool.begin().await?;
        let result =
            sqlx::query("DELETE FROM scratch WHERE id = ? AND scratch_type = ? AND payload = ?")
                .bind(id)
                .bind(scratch_type.to_string())
                .bind(serde_json::to_string(expected)?)
                .execute(&mut *tx)
                .await?;
        crate::ui_changes::commit(tx, pool, crate::ui_changes::UiChange::Scratch).await?;
        Ok(result.rows_affected())
    }

    pub async fn delete(
        pool: &SqlitePool,
        id: Uuid,
        scratch_type: &ScratchType,
    ) -> Result<u64, sqlx::Error> {
        let mut tx = pool.begin().await?;
        let scratch_type_str = scratch_type.to_string();
        let result = sqlx::query!(
            "DELETE FROM scratch WHERE id = $1 AND scratch_type = $2",
            id,
            scratch_type_str
        )
        .execute(&mut *tx)
        .await?;
        crate::ui_changes::commit(tx, pool, crate::ui_changes::UiChange::Scratch).await?;
        Ok(result.rows_affected())
    }

    pub async fn find_by_rowid(
        pool: &SqlitePool,
        rowid: i64,
    ) -> Result<Option<Self>, ScratchError> {
        let row = sqlx::query_as!(
            ScratchRow,
            r#"
            SELECT
                id              as "id!: Uuid",
                scratch_type,
                payload,
                created_at      as "created_at!: DateTime<Utc>",
                updated_at      as "updated_at!: DateTime<Utc>"
            FROM scratch
            WHERE rowid = $1
            "#,
            rowid
        )
        .fetch_optional(pool)
        .await?;

        let scratch = row.map(Scratch::try_from).transpose()?;
        Ok(scratch)
    }
}

#[cfg(test)]
mod pet_preferences_tests {
    use serde_json::json;
    use sqlx::SqlitePool;
    use uuid::Uuid;

    use super::{Scratch, ScratchType, UiPreferencesData, UpdateScratch};

    #[test]
    fn older_preferences_restore_without_a_pet_field() {
        let preferences: UiPreferencesData = serde_json::from_value(json!({
            "expanded": { "notes-section": true }
        }))
        .unwrap();
        assert!(preferences.pet_preferences.is_none());
        assert_eq!(preferences.expanded.get("notes-section"), Some(&true));
    }

    #[test]
    fn pet_preferences_round_trip_without_losing_other_preferences() {
        let pet = json!({ "selectedId": "imported-pet", "hidden": true });
        let preferences: UiPreferencesData = serde_json::from_value(json!({
            "pet_preferences": pet,
            "is_right_sidebar_visible": false,
            "selected_project_id": "existing-project"
        }))
        .unwrap();
        let restored: UiPreferencesData =
            serde_json::from_str(&serde_json::to_string(&preferences).unwrap()).unwrap();
        assert_eq!(restored.pet_preferences.as_deref(), Some(&pet));
        assert_eq!(restored.is_right_sidebar_visible, Some(false));
        assert_eq!(
            restored.selected_project_id.as_deref(),
            Some("existing-project")
        );
    }

    #[tokio::test]
    async fn ordinary_ui_updates_preserve_pet_preferences_until_explicitly_replaced() {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::query("CREATE TABLE scratch(id BLOB, scratch_type TEXT, payload TEXT, created_at TEXT DEFAULT CURRENT_TIMESTAMP, updated_at TEXT DEFAULT CURRENT_TIMESTAMP, PRIMARY KEY(id, scratch_type))")
            .execute(&pool).await.unwrap();
        let id = Uuid::new_v4();
        let update = |data| {
            let update: UpdateScratch = serde_json::from_value(json!({
                "payload": { "type": "UI_PREFERENCES", "data": data }
            }))
            .unwrap();
            let pool = &pool;
            async move {
                Scratch::update(pool, id, &ScratchType::UiPreferences, &update)
                    .await
                    .unwrap()
            }
        };
        let stale_autosave = update(json!({ "is_right_sidebar_visible": false }));
        let pet = json!({ "selected": "lvk-rabbit", "notificationOwner": Uuid::new_v4() });
        update(json!({ "pet_preferences": pet, "is_right_sidebar_visible": true })).await;
        let saved = serde_json::to_value(stale_autosave.await).unwrap();
        assert_eq!(saved["payload"]["data"]["pet_preferences"], pet);
        assert_eq!(saved["payload"]["data"]["is_right_sidebar_visible"], false);
        let cleared =
            serde_json::to_value(update(json!({ "pet_preferences": null })).await).unwrap();
        assert_eq!(
            cleared.pointer("/payload/data/pet_preferences"),
            Some(&serde_json::Value::Null)
        );
    }
}
