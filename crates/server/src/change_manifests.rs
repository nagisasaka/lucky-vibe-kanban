//! Shared Project history. Only the recorded Issue proves Project membership.
//! A Run, current Workspace link or publication is not a prerequisite for history.
use std::collections::{BTreeMap, BTreeSet};

use api_types::issue_search_mcp::KeywordOperator;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use db::{issue_search::normalized_chars, models::repository_state::RepositoryMemoryStore};
use futures_util::TryStreamExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{QueryBuilder, Sqlite, SqliteConnection};
use ts_rs::TS;
use utils::repository_memory::{ChangeManifest, SemanticChanges};
use uuid::Uuid;

use crate::error::ApiError;

#[derive(Default, Deserialize, Serialize, JsonSchema, TS)]
#[ts(optional_fields)]
pub struct ManifestQuery {
    /// Issue UUIDs or keys (any).
    pub issue_ids: Option<Vec<String>>,
    pub repository_id: Option<Uuid>,
    pub workspace_id: Option<Uuid>,
    /// Literal terms in semantic content, each at least two normalized Unicode characters.
    pub keywords: Option<Vec<String>>,
    /// Combine terms with and (default) or or.
    #[ts(optional, type = "'and' | 'or'")]
    pub operator: Option<KeywordOperator>,
    /// Literal substring of a changed path.
    pub changed_path: Option<String>,
    /// Prefix of source_commit only.
    pub commit_sha: Option<String>,
    /// Inclusive creation time.
    pub since: Option<DateTime<Utc>>,
    /// Exclusive creation time.
    pub until: Option<DateTime<Utc>>,
    /// Include full records instead of summaries (default false).
    pub include_details: Option<bool>,
    /// Default 20, capped at 50.
    #[ts(optional, type = "number")]
    #[schemars(range(min = 1))]
    pub limit: Option<u64>,
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ManifestKey {
    pub repository_id: Uuid,
    pub event_id: Uuid,
}

#[derive(Debug, Serialize, TS)]
pub struct ManifestFields {
    pub repository_id: Uuid,
    pub event_id: Uuid,
    pub workspace_id: Uuid,
    pub issue_id: Uuid,
    pub simple_id: String,
    pub created_at: DateTime<Utc>,
    pub base_commit: String,
    pub source_commit: String,
    pub changed_path_count: usize,
}

#[derive(Debug, Serialize, TS)]
#[serde(untagged)]
pub enum ManifestItem {
    Summary {
        #[serde(flatten)]
        fields: ManifestFields,
        summary: String,
    },
    Detail {
        #[serde(flatten)]
        fields: ManifestFields,
        target_branch: Option<String>,
        changed_paths: Vec<String>,
        #[serde(flatten)]
        semantics: Box<SemanticChanges>,
    },
}

#[derive(Debug, Serialize, TS)]
pub struct ManifestPage {
    pub project_id: Uuid,
    pub items: Vec<ManifestItem>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
    pub observed_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub issue_ids: Option<BTreeSet<Uuid>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub run_session_id: Option<Uuid>,
}

#[derive(Default, Serialize)]
pub(crate) struct Selection {
    pub runs: Option<Vec<Uuid>>,
    pub records: Option<Vec<ManifestKey>>,
    pub issues_only: bool,
}

type Position = (DateTime<Utc>, Uuid, Uuid);

#[derive(Serialize, Deserialize)]
struct Cursor {
    scope: [u8; 32],
    after: Position,
}

fn normalize(text: &str) -> String {
    normalized_chars(text).collect()
}

fn matches_terms(changes: &SemanticChanges, terms: &[String], any: bool) -> bool {
    // Traverse only string values of the semantic projection. Each string is
    // independent, so phrases cannot span two fields or match JSON syntax.
    fn collect(value: serde_json::Value, fields: &mut Vec<String>) {
        use serde_json::Value;
        match value {
            Value::String(s) => fields.push(normalize(&s)),
            Value::Array(a) => a.into_iter().for_each(|v| collect(v, fields)),
            Value::Object(o) => o.into_values().for_each(|v| collect(v, fields)),
            _ => {}
        }
    }
    let mut fields = vec![];
    collect(serde_json::json!(changes), &mut fields);
    let found = |term: &String| fields.iter().any(|s| s.contains(term));
    if any {
        terms.iter().any(found)
    } else {
        terms.iter().all(found)
    }
}

// Keep UUID columns bare for indexed lookups. The table has no Project column.
fn candidates(
    q: &ManifestQuery,
    selection: &Selection,
    columns: &'static str,
) -> QueryBuilder<Sqlite> {
    let mut sql = QueryBuilder::new(columns);
    sql.push(
        " FROM repository_change_manifests m JOIN local_issues i
              ON i.id=unhex(json_extract(m.payload,'$.task_id'),'-') WHERE 1",
    );
    if let Some(ids) = &q.issue_ids {
        let ids = serde_json::json!(ids).to_string();
        sql.push(" AND (i.id IN (SELECT unhex(value,'-') FROM json_each(")
            .push_bind(ids.clone())
            .push(")) OR i.simple_id COLLATE NOCASE IN (SELECT value FROM json_each(")
            .push_bind(ids)
            .push(")))");
    }
    if let Some(id) = q.repository_id {
        sql.push(" AND m.repository_id=").push_bind(id);
    }
    if let Some(id) = q.workspace_id {
        sql.push(" AND m.workspace_id=").push_bind(id);
    }
    if let Some(ids) = &selection.runs {
        sql.push(" AND m.id IN (SELECT unhex(value,'-') FROM json_each(")
            .push_bind(serde_json::json!(ids).to_string())
            .push("))");
    }
    if let Some(keys) = &selection.records {
        sql.push(" AND (m.repository_id,m.id) IN (SELECT unhex(value->>'repository_id','-'),unhex(value->>'event_id','-') FROM json_each(")
            .push_bind(serde_json::json!(keys).to_string()).push("))");
    }
    sql
}

pub(crate) async fn target_projects(
    conn: &mut SqliteConnection,
    q: &ManifestQuery,
    selection: &Selection,
) -> Result<Vec<Uuid>, sqlx::Error> {
    candidates(q, selection, "SELECT DISTINCT i.project_id")
        .build_query_scalar()
        .fetch_all(conn)
        .await
}

#[derive(sqlx::FromRow)]
struct Candidate {
    repository_id: Uuid,
    id: Uuid,
    workspace_id: Uuid,
    payload: String,
    issue_id: Uuid,
    simple_id: String,
}

pub(crate) async fn search(
    conn: &mut SqliteConnection,
    project_id: Uuid,
    mut q: ManifestQuery,
    selection: Selection,
) -> Result<ManifestPage, ApiError> {
    let limit = q.limit.unwrap_or(20).min(50) as usize;
    if limit == 0
        || q.issue_ids.as_ref().is_some_and(Vec::is_empty)
        || selection.runs.as_ref().is_some_and(Vec::is_empty)
        || selection.records.as_ref().is_some_and(Vec::is_empty)
        || q.operator.is_some() && q.keywords.is_none()
        || q.commit_sha
            .as_ref()
            .is_some_and(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_hexdigit()))
        || q.since.zip(q.until).is_some_and(|(a, b)| a >= b)
    {
        return Err("Invalid history filters".into());
    }
    let terms = q
        .keywords
        .as_ref()
        .map(|terms| terms.iter().map(|s| normalize(s)).collect::<Vec<_>>());
    if terms
        .as_ref()
        .is_some_and(|v| v.is_empty() || v.iter().any(|s| s.chars().count() < 2))
    {
        return Err("Keywords require at least two normalized characters".into());
    }
    let cursor = q.cursor.take();
    let scope: [u8; 32] =
        Sha256::digest(serde_json::to_vec(&(project_id, &q, &selection)).expect("history filters"))
            .into();
    let after = cursor
        .map(|c| {
            (c.len() <= 512)
                .then(|| URL_SAFE_NO_PAD.decode(c).ok())
                .flatten()
                .and_then(|bytes| serde_json::from_slice::<Cursor>(&bytes).ok())
                .filter(|c| c.scope == scope)
                .map(|c| c.after)
                .ok_or("Invalid history cursor")
        })
        .transpose()?;
    let mut ids = selection.issues_only.then(BTreeSet::new);
    let mut newest = BTreeMap::new();
    let mut sql = candidates(
        &q,
        &selection,
        "SELECT m.repository_id,m.id,m.workspace_id,m.payload,i.id AS issue_id,i.simple_id",
    );
    sql.push(" AND i.project_id=").push_bind(project_id);
    let mut rows = sql.build_query_as::<Candidate>().fetch(conn);
    while let Some(row) = rows.try_next().await? {
        let m = RepositoryMemoryStore::decode_event(
            row.repository_id,
            row.id,
            row.workspace_id,
            &row.payload,
        )?;
        let pos = (m.created_at, m.repository_id, m.event_id);
        if m.task_id != Some(row.issue_id)
            || after.is_some_and(|a| pos >= a)
            || q.since.is_some_and(|s| m.created_at < s)
            || q.until.is_some_and(|u| m.created_at >= u)
            || q.commit_sha.as_ref().is_some_and(|s| {
                !m.source_commit
                    .get(..s.len())
                    .is_some_and(|v| v.eq_ignore_ascii_case(s))
            })
            || q.changed_path
                .as_ref()
                .is_some_and(|s| !m.changed_paths.iter().any(|p| p.contains(s)))
            || terms.as_ref().is_some_and(|t| {
                !matches_terms(
                    &m.semantics,
                    t,
                    matches!(q.operator, Some(KeywordOperator::Or)),
                )
            })
        {
            continue;
        }
        if let Some(ids) = &mut ids {
            ids.insert(row.issue_id);
        } else {
            newest.insert(pos, (m, row.issue_id, row.simple_id));
            if newest.len() > limit + 1 {
                newest.pop_first();
            }
        }
    }
    let mut items = Vec::new();
    let mut bytes = 2;
    let mut last = None;
    let mut has_more = false;
    for (pos, (m, issue_id, simple_id)) in newest.into_iter().rev() {
        let item = project(m, issue_id, simple_id, q.include_details.unwrap_or(false));
        let size =
            serde_json::to_vec(&item).expect("history item").len() + usize::from(!items.is_empty());
        if items.len() == limit || (!items.is_empty() && bytes + size > 32 * 1024) {
            has_more = true;
            break;
        }
        bytes += size;
        items.push(item);
        last = Some(pos);
    }
    let next_cursor = has_more.then(|| {
        URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&Cursor {
                scope,
                after: last.expect("nonempty page"),
            })
            .expect("history cursor"),
        )
    });
    Ok(ManifestPage {
        project_id,
        items,
        has_more,
        next_cursor,
        observed_at: Utc::now(),
        issue_ids: ids,
        run_session_id: None,
    })
}

fn project(m: ChangeManifest, issue_id: Uuid, simple_id: String, details: bool) -> ManifestItem {
    let fields = ManifestFields {
        repository_id: m.repository_id,
        event_id: m.event_id,
        workspace_id: m.workspace_id,
        issue_id,
        simple_id,
        created_at: m.created_at,
        base_commit: m.base_commit,
        source_commit: m.source_commit,
        changed_path_count: m.changed_paths.len(),
    };
    if details {
        ManifestItem::Detail {
            fields,
            target_branch: m.target_branch,
            changed_paths: m.changed_paths,
            semantics: Box::new(m.semantics),
        }
    } else {
        ManifestItem::Summary {
            fields,
            summary: m.semantics.summary,
        }
    }
}
