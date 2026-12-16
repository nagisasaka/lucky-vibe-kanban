//! Instance-wide instructions for the general MCP catalog. The browser is the
//! only editor. Missing values inherit the bundled text, including after upgrades.
use std::{
    collections::{BTreeMap, HashSet},
    sync::LazyLock,
};

use axum::{Extension, Json, Router, extract::State, http::StatusCode, routing::get};
use rmcp::model::Tool;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Executor, Sqlite, SqlitePool};
use ts_rs::TS;

use super::{
    CATALOG,
    environment_settings::{Error, admin, admin_transaction},
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, TS, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[serde(rename_all = "lowercase")]
pub enum InteractionTiming {
    Before,
    After,
}

use InteractionTiming::{After, Before};

#[derive(Serialize, TS)]
pub struct InteractionEntry {
    function: String,
    timing: InteractionTiming,
    standard: String,
    content: Option<String>,
}

#[derive(Serialize, TS)]
pub struct InteractionSettingsView {
    #[ts(type = "number")]
    revision: i64,
    entries: Vec<InteractionEntry>,
}

#[derive(Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct InteractionChange {
    function: String,
    timing: InteractionTiming,
    // Require an explicit null to reset. An omitted field is a malformed edit.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    content: Option<String>,
}

#[derive(Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct SaveInteractionSettings {
    #[ts(type = "number")]
    revision: i64,
    changes: Vec<InteractionChange>,
}

type Instructions = BTreeMap<String, BTreeMap<InteractionTiming, String>>;

static STANDARD: LazyLock<Instructions> = LazyLock::new(|| {
    serde_yaml::from_str(include_str!(
        "../../../../assets/instructions/interaction.yaml"
    ))
    .expect("bundled interaction instructions")
});

pub(super) fn standard(function: &str, timing: InteractionTiming) -> &'static str {
    STANDARD
        .get(function)
        .and_then(|pair| pair.get(&timing))
        .map_or("", String::as_str)
}

#[derive(Default)]
pub(super) struct Settings {
    revision: i64,
    overrides: Instructions,
}

impl Settings {
    fn content(&self, name: &str, timing: InteractionTiming) -> Option<&str> {
        self.overrides.get(name)?.get(&timing).map(String::as_str)
    }

    fn view(&self) -> InteractionSettingsView {
        let mut entries = Vec::with_capacity(CATALOG.len() * 2);
        for tool in CATALOG.iter() {
            for timing in [Before, After] {
                entries.push(InteractionEntry {
                    function: tool.name.to_string(),
                    timing,
                    standard: standard(&tool.name, timing).into(),
                    content: self.content(&tool.name, timing).map(str::to_owned),
                });
            }
        }
        InteractionSettingsView {
            revision: self.revision,
            entries,
        }
    }

    pub(super) fn add_pre(&self, tool: &mut Tool) {
        let text = self
            .content(&tool.name, Before)
            .unwrap_or_else(|| standard(&tool.name, Before));
        if !text.is_empty() {
            let description = tool
                .description
                .get_or_insert_with(Default::default)
                .to_mut();
            description.push_str("\n\nPre-call Instructions\n");
            description.push_str(text);
            // Claude Code stops at the first double LF. Preserve paragraph breaks
            // in D and Pre using CRLF on the wire, leaving both sources intact.
            *description = description.replace("\r\n", "\n").replace('\n', "\r\n");
        }
    }
}

async fn load(conn: impl Executor<'_, Database = Sqlite>) -> anyhow::Result<Settings> {
    let row = sqlx::query_as::<_, (i64, String)>(
        "SELECT revision, settings FROM interaction_settings WHERE id=1",
    )
    .fetch_optional(conn)
    .await?;
    let Some((revision, json)) = row else {
        return Ok(Settings::default());
    };
    Ok(Settings {
        revision,
        overrides: serde_json::from_str(&json)?,
    })
}

// A storage failure must neither restore disabled instructions nor turn an
// already accepted operation into an error that encourages a retry.
pub(super) async fn current(pool: &SqlitePool) -> Option<Settings> {
    load(pool).await.map_err(unavailable).ok()
}

// A complete tool result passed back as input. The flattened domain type
// validates the remaining fields, including rejection of unknown fields.
#[derive(Deserialize, schemars::JsonSchema)]
#[schemars(deny_unknown_fields)]
pub(super) struct Delivered<T> {
    #[serde(flatten)]
    pub value: T,
    /// Optional guidance from the previous response. It never grants approval.
    #[serde(default, rename = "post_call_instructions")]
    _post: String,
}

pub(super) async fn add_post(pool: &SqlitePool, name: &str, value: &mut Value) {
    // Only these tools use a positive top-level offset exclusively for
    // continuation of one text. Lists, byte ranges and logs keep their Post.
    if matches!(
        name,
        "get_issue"
            | "get_issue_version"
            | "diff_issue_versions"
            | "get_issue_comment"
            | "get_design_note"
            | "get_run"
            | "get_run_result"
            | "get_question"
            | "get_run_command"
    ) && value["offset"].as_u64().is_some_and(|offset| offset > 0)
    {
        return;
    }
    // The authenticated dispatcher has already resolved the catalog name.
    // Read just this value on every reply, including receipt replays.
    let saved = sqlx::query_scalar::<_, Option<String>>(
        "SELECT json_extract(settings, ?) FROM interaction_settings WHERE id=1",
    )
    .bind(format!("$.{name}.after"))
    .fetch_optional(pool)
    .await;
    let Ok(saved) = saved.map_err(unavailable) else {
        return;
    };
    let text = saved
        .as_ref()
        .and_then(|v| v.as_deref())
        .unwrap_or_else(|| standard(name, After));
    if !text.is_empty()
        && let Value::Object(fields) = value
    {
        fields
            .entry("post_call_instructions")
            .or_insert_with(|| text.into());
    }
}

pub fn router(pool: SqlitePool) -> Router {
    Router::new()
        .route("/api/interaction-settings", get(read).put(save))
        .with_state(pool)
}

fn unavailable(_: impl std::fmt::Display) -> Error {
    tracing::error!("Interaction settings storage failed");
    (
        StatusCode::SERVICE_UNAVAILABLE,
        "Interaction settings unavailable".into(),
    )
}

async fn read(
    State(pool): State<SqlitePool>,
    Extension(p): Extension<server_access::Principal>,
) -> Result<Json<InteractionSettingsView>, Error> {
    admin(&p)?;
    Ok(Json(load(&pool).await.map_err(unavailable)?.view()))
}

async fn save(
    State(pool): State<SqlitePool>,
    Extension(p): Extension<server_access::Principal>,
    Json(input): Json<SaveInteractionSettings>,
) -> Result<Json<InteractionSettingsView>, Error> {
    admin(&p)?;
    let mut seen = HashSet::new();
    if input.changes.is_empty()
        || input.changes.iter().any(|change| {
            !seen.insert((&change.function, change.timing))
                || !CATALOG.iter().any(|t| t.name == change.function)
        })
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Expected unique changes to known MCP functions".into(),
        ));
    }

    let mut tx = admin_transaction(&pool, &p).await?;
    let mut settings = load(&mut *tx).await.map_err(unavailable)?;
    if input.revision != settings.revision {
        return Err((
            StatusCode::CONFLICT,
            "Settings changed; reload before saving".into(),
        ));
    }
    for change in input.changes {
        if let Some(text) = change.content {
            settings
                .overrides
                .entry(change.function)
                .or_default()
                .insert(change.timing, text);
        } else if let Some(pair) = settings.overrides.get_mut(&change.function) {
            pair.remove(&change.timing);
            if pair.is_empty() {
                settings.overrides.remove(&change.function);
            }
        }
    }
    let json = serde_json::to_string(&settings.overrides).map_err(unavailable)?;
    if json.len() > 1024 * 1024 {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "Saved instructions exceed 1 MiB".into(),
        ));
    }
    settings.revision = settings
        .revision
        .checked_add(1)
        .ok_or_else(|| unavailable("revision overflow"))?;
    sqlx::query("INSERT INTO interaction_settings(id,revision,settings) VALUES(1,?,?) ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,settings=excluded.settings")
        .bind(settings.revision).bind(json).execute(&mut *tx).await.map_err(unavailable)?;
    sqlx::query("INSERT INTO access_audit(at,actor,channel,action,target,outcome) VALUES(strftime('%s','now'),?,'web','interaction-settings-save',?,'success')")
        .bind(p.user_id.to_string()).bind(settings.revision.to_string()).execute(&mut *tx).await.map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(Json(settings.view()))
}

#[cfg(all(test, target_os = "linux"))]
#[path = "interaction_settings_tests.rs"]
mod tests;
