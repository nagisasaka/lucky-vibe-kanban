//! Shared Project history. Only the recorded Issue proves Project membership.
//! A Run, current Workspace link or publication is not a prerequisite for history.
use std::collections::BTreeSet;

use api_types::issue_search_mcp::{IssueQueryFailure, KeywordOperator};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use db::{
    issue_search::keyword_match,
    manifest_search::{repair_batch, timestamp},
    models::repository_state::RepositoryMemoryStore,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{QueryBuilder, Sqlite, SqliteConnection, SqlitePool, Transaction};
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

#[cfg(test)]
pub(crate) mod tests;

// Use the timeline in order for normal pages. For keyword searches drive
// rowid lookups from FTS hits, including for very selective or absent terms.
fn candidates(
    q: &ManifestQuery,
    selection: &Selection,
    columns: &'static str,
    terms: Option<String>,
) -> QueryBuilder<Sqlite> {
    let mut sql = QueryBuilder::new(columns);
    if terms.is_some() {
        sql.push(" FROM manifest_search_fts CROSS JOIN manifest_search s ON s.key=manifest_search_fts.rowid");
    } else {
        sql.push(" FROM manifest_search s");
    }
    sql.push(" JOIN local_issues i ON i.id=s.issue_id AND i.project_id=s.project_id WHERE 1");
    if let Some(terms) = terms {
        sql.push(" AND manifest_search_fts MATCH ").push_bind(terms);
    }
    if let Some(ids) = &q.issue_ids {
        let ids = serde_json::json!(ids).to_string();
        sql.push(" AND (i.id IN (SELECT unhex(value,'-') FROM json_each(")
            .push_bind(ids.clone())
            .push(")) OR i.simple_id COLLATE NOCASE IN (SELECT value FROM json_each(")
            .push_bind(ids)
            .push(")))");
    }
    if let Some(id) = q.repository_id {
        sql.push(" AND s.repository_id=").push_bind(id);
    }
    if let Some(id) = q.workspace_id {
        sql.push(" AND s.workspace_id=").push_bind(id);
    }
    if let Some(ids) = &selection.runs {
        sql.push(" AND s.event_id IN (SELECT unhex(value,'-') FROM json_each(")
            .push_bind(serde_json::json!(ids).to_string())
            .push("))");
    }
    if let Some(keys) = &selection.records {
        sql.push(" AND (s.repository_id,s.event_id) IN (SELECT unhex(value->>'repository_id','-'),unhex(value->>'event_id','-') FROM json_each(")
            .push_bind(serde_json::json!(keys).to_string()).push("))");
    }
    sql
}

/// Keep the authorized snapshot only when its index is complete. A repair
/// releases the connection and requires fresh Project resolution and access checks.
pub(crate) async fn ready_snapshot(
    pool: &SqlitePool,
    mut tx: Transaction<'static, Sqlite>,
    project: Uuid,
) -> sqlx::Result<Option<Transaction<'static, Sqlite>>> {
    let pending = sqlx::query(
        "SELECT 1 FROM manifest_search INDEXED BY manifest_search_pending
         WHERE created_at IS NULL AND project_id=? LIMIT 1",
    )
    .bind(project)
    .fetch_optional(&mut *tx)
    .await?;
    if pending.is_none() {
        return Ok(Some(tx));
    }
    tx.rollback().await?;
    repair_batch(pool, Some(project)).await?;
    Ok(None)
}

pub(crate) async fn target_projects(
    conn: &mut SqliteConnection,
    q: &ManifestQuery,
    selection: &Selection,
) -> Result<Vec<Uuid>, sqlx::Error> {
    candidates(q, selection, "SELECT DISTINCT i.project_id", None)
        .build_query_scalar()
        .fetch_all(conn)
        .await
}

#[derive(sqlx::FromRow)]
struct Candidate {
    repository_id: Uuid,
    event_id: Uuid,
    workspace_id: Uuid,
    created_at: String,
    issue_id: Uuid,
    simple_id: String,
}

// Only validation returns public, static diagnostics. Storage and consistency
// failures stay on the normal ApiError path.
pub(crate) fn validate_filters(
    q: &ManifestQuery,
    selection: &Selection,
) -> Result<Option<String>, &'static str> {
    if q.limit == Some(0) {
        return Err(IssueQueryFailure::InvalidLimit.message());
    }
    if q.issue_ids.as_ref().is_some_and(Vec::is_empty) {
        return Err("Supply at least one Issue in issue_ids or omit issue_ids.");
    }
    if selection.runs.as_ref().is_some_and(Vec::is_empty) {
        return Err("Supply at least one Run in run_ids or omit run_ids.");
    }
    if selection.records.as_ref().is_some_and(Vec::is_empty) {
        return Err("Supply at least one record in manifests or omit manifests.");
    }
    if q.operator.is_some() && q.keywords.is_none() {
        return Err("Supply keywords when using operator or omit operator.");
    }
    if q.commit_sha
        .as_ref()
        .is_some_and(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err("Use a non-empty hexadecimal prefix of source_commit for commit_sha.");
    }
    if q.since.zip(q.until).is_some_and(|(a, b)| a >= b) {
        return Err("since must be earlier than until.");
    }
    q.keywords
        .as_ref()
        .map(|terms| keyword_match(terms, matches!(q.operator, Some(KeywordOperator::Or))))
        .transpose()
        .map_err(|_| IssueQueryFailure::InvalidKeyword.message())
}

pub(crate) struct PageBoundary {
    scope: [u8; 32],
    after: Option<Position>,
}

pub(crate) fn page_boundary(
    project_id: Uuid,
    q: &mut ManifestQuery,
    selection: &Selection,
) -> Result<PageBoundary, &'static str> {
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
                .ok_or(IssueQueryFailure::InvalidCursor.message())
        })
        .transpose()?;
    Ok(PageBoundary { scope, after })
}

pub(crate) async fn search(
    conn: &mut SqliteConnection,
    project_id: Uuid,
    mut q: ManifestQuery,
    selection: Selection,
) -> Result<ManifestPage, ApiError> {
    let terms = validate_filters(&q, &selection)?;
    let boundary = page_boundary(project_id, &mut q, &selection)?;
    search_page(conn, project_id, q, selection, terms, boundary).await
}

pub(crate) async fn search_page(
    conn: &mut SqliteConnection,
    project_id: Uuid,
    q: ManifestQuery,
    selection: Selection,
    terms: Option<String>,
    PageBoundary { scope, after }: PageBoundary,
) -> Result<ManifestPage, ApiError> {
    let limit = q.limit.unwrap_or(20).min(50) as usize;
    let columns = if selection.issues_only {
        "SELECT DISTINCT i.id"
    } else {
        "SELECT s.repository_id,s.event_id,s.workspace_id,s.created_at,s.issue_id,i.simple_id"
    };
    let mut sql = candidates(&q, &selection, columns, terms);
    sql.push(" AND s.project_id=").push_bind(project_id);
    if let Some(since) = q.since {
        sql.push(" AND s.created_at>=").push_bind(timestamp(since));
    }
    if let Some(until) = q.until {
        sql.push(" AND s.created_at<").push_bind(timestamp(until));
    }
    if let Some(sha) = &q.commit_sha {
        sql.push(" AND s.source_commit LIKE ")
            .push_bind(format!("{sha}%"));
    }
    if let Some(path) = &q.changed_path {
        sql.push(" AND EXISTS(SELECT 1 FROM json_each(s.changed_paths) WHERE instr(value,")
            .push_bind(path.clone())
            .push(")>0)");
    }
    if selection.issues_only {
        let ids = sql.build_query_scalar().fetch_all(conn).await?;
        return Ok(ManifestPage {
            project_id,
            items: vec![],
            has_more: false,
            next_cursor: None,
            observed_at: Utc::now(),
            issue_ids: Some(ids.into_iter().collect()),
            run_session_id: None,
        });
    }
    if let Some((time, repo, id)) = after {
        sql.push(" AND (s.created_at,s.repository_id,s.event_id)<(")
            .push_bind(timestamp(time))
            .push(",")
            .push_bind(repo)
            .push(",")
            .push_bind(id)
            .push(")");
    }
    sql.push(" ORDER BY s.created_at DESC,s.repository_id DESC,s.event_id DESC LIMIT ")
        .push_bind((limit + 1) as i64);
    let rows = sql
        .build_query_as::<Candidate>()
        .fetch_all(&mut *conn)
        .await?;
    let mut items = Vec::new();
    let mut bytes = 2;
    let mut last = None;
    let mut has_more = rows.len() > limit;
    for row in rows.into_iter().take(limit) {
        let m = RepositoryMemoryStore::read_event_on(row.repository_id, conn, row.event_id)
            .await?
            .ok_or("Missing indexed Manifest")?;
        if m.task_id != Some(row.issue_id)
            || m.workspace_id != row.workspace_id
            || timestamp(m.created_at) != row.created_at
        {
            return Err("Inconsistent Manifest index".into());
        }
        let pos = (m.created_at, m.repository_id, m.event_id);
        let item = project(
            m,
            row.issue_id,
            row.simple_id,
            q.include_details.unwrap_or(false),
        );
        let size =
            serde_json::to_vec(&item).expect("history item").len() + usize::from(!items.is_empty());
        if !items.is_empty() && bytes + size > 32 * 1024 {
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
        issue_ids: None,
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
