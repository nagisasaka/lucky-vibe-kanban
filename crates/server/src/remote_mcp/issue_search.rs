//! The Issue discovery query shared by both MCP transports.
use api_types::{
    AllIssues, IssueArchiveFilter,
    issue_search_mcp::{
        IssueMechanicalFilters, IssuePageArgs, IssueQueryFailure, IssueSearchMode, KeywordOperator,
        McpIssueSearchArgs,
    },
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use db::issue_embedding::DocumentSource;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{QueryBuilder, Row, Sqlite, SqliteConnection, SqlitePool, sqlite::SqliteRow};
use utils::mcp_error::Category;
use uuid::Uuid;

use crate::issue_embedding::{self, EmbeddingError};

// Imports can store RFC3339 timestamps while SQLite defaults use a space.
// Compare a single UTC representation with the Board's millisecond precision.
const CREATED_TIME_KEY: &str =
    "coalesce(strftime('%Y-%m-%d %H:%M:%f', i.created_at), i.created_at)";

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error("Issue discovery request failed: {0:?}")]
    Input(IssueQueryFailure),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Embedding(#[from] EmbeddingError),
    #[error("Semantic result has no finite distance")]
    InvalidDistance,
}

impl Error {
    pub(super) fn code(&self) -> IssueQueryFailure {
        match self {
            Self::Input(code) => *code,
            Self::Database(error) | Self::Embedding(EmbeddingError::Database(error)) => {
                match super::errors::database_category(error) {
                    Category::NotFound => IssueQueryFailure::NotFound,
                    Category::Busy => IssueQueryFailure::Busy,
                    Category::Unavailable => IssueQueryFailure::Unavailable,
                    _ => IssueQueryFailure::Internal,
                }
            }
            Self::Embedding(EmbeddingError::InvalidQuery) => IssueQueryFailure::InvalidSemantic,
            Self::Embedding(EmbeddingError::Busy) => IssueQueryFailure::Busy,
            Self::Embedding(_) => IssueQueryFailure::Unavailable,
            Self::InvalidDistance => IssueQueryFailure::Internal,
        }
    }

    pub(super) fn as_diagnostic(&self) -> anyhow::Error {
        let failure = self.code();
        let category = match failure {
            IssueQueryFailure::NotFound => Category::NotFound,
            IssueQueryFailure::Busy => Category::Busy,
            IssueQueryFailure::Unavailable => Category::Unavailable,
            IssueQueryFailure::Internal => Category::Internal,
            _ => Category::Validation,
        };
        super::errors::rejection_with_message(category, failure.message())
    }
}

#[derive(Serialize)]
pub(super) enum Query {
    List,
    Keyword(String),
    Semantic(String),
}

impl Query {
    pub(super) fn from_args(
        args: McpIssueSearchArgs,
    ) -> Result<(Uuid, IssuePageArgs, IssueMechanicalFilters, Self), Error> {
        let search = match (args.mode, args.keywords, args.operator, args.query) {
            (IssueSearchMode::Keyword, Some(terms), operator, None) => {
                let any = matches!(operator, Some(KeywordOperator::Or));
                let expression = db::issue_search::keyword_match(&terms, any)
                    .map_err(|_| Error::Input(IssueQueryFailure::InvalidKeyword))?;
                Self::Keyword(expression)
            }
            (IssueSearchMode::Semantic, None, None, Some(text)) if !text.trim().is_empty() => {
                Self::Semantic(text)
            }
            (IssueSearchMode::Semantic, None, None, Some(_)) => {
                return Err(Error::Input(IssueQueryFailure::InvalidSemantic));
            }
            (IssueSearchMode::Semantic, ..) => {
                return Err(Error::Input(IssueQueryFailure::SemanticArguments));
            }
            (IssueSearchMode::Keyword, ..) => {
                return Err(Error::Input(IssueQueryFailure::KeywordArguments));
            }
        };
        Ok((args.project_id, args.page, args.filters, search))
    }
}

pub(super) enum Projection<'a> {
    Remote(&'a str),
    Stdio(&'a str),
}

impl Projection<'_> {
    fn base_url(&self) -> &str {
        match self {
            Self::Remote(url) | Self::Stdio(url) => url,
        }
    }

    fn ui_origin(&self) -> Option<&str> {
        let url = self.base_url();
        server_access::validate_public_url(url)
            .is_ok()
            .then_some(url)
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct Cursor {
    scope: [u8; 32],
    position: Position,
}

#[derive(Debug, Deserialize, Serialize)]
enum Position {
    CreatedAt(String, Uuid),
    Distance(u64, Uuid),
}

impl Cursor {
    fn decode(value: &str, scope: [u8; 32], semantic: bool) -> Result<Position, Error> {
        let invalid = || Error::Input(IssueQueryFailure::InvalidCursor);
        if value.len() > 512 {
            return Err(invalid());
        }
        let bytes = URL_SAFE_NO_PAD.decode(value).map_err(|_| invalid())?;
        let cursor: Self = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if cursor.scope != scope
            || match &cursor.position {
                Position::CreatedAt(_, _) => semantic,
                Position::Distance(distance, _) => {
                    !semantic || !f64::from_bits(*distance).is_finite()
                }
            }
        {
            return Err(invalid());
        }
        Ok(cursor.position)
    }

    fn encode(&self) -> String {
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(self).expect("Issue search cursor"))
    }
}

enum Index {
    None,
    Keyword(String),
    Semantic(Vec<u8>),
}

#[cfg(test)]
mod tests;

pub(super) async fn read(
    pool: &SqlitePool,
    project: Uuid,
    page: IssuePageArgs,
    mut filters: IssueMechanicalFilters,
    query: Query,
    projection: Projection<'_>,
) -> Result<Value, Error> {
    if !(1..=200).contains(&page.limit) {
        return Err(Error::Input(IssueQueryFailure::InvalidLimit));
    }
    let archived = page.archived.unwrap_or(if matches!(query, Query::List) {
        IssueArchiveFilter::State(false)
    } else {
        IssueArchiveFilter::Scope(AllIssues::All)
    });
    if let Some(priority) = &mut filters.priority {
        *priority = priority.trim().to_ascii_lowercase();
        if !matches!(priority.as_str(), "urgent" | "high" | "medium" | "low") {
            return Err(Error::Input(IssueQueryFailure::InvalidPriority));
        }
    }
    let model = matches!(query, Query::Semantic(_)).then_some(issue_embedding::fingerprint());
    let scope = Sha256::digest(
        serde_json::to_vec(&(project, archived, &filters, &query, model))
            .expect("Issue search scope"),
    )
    .into();
    let position = page
        .cursor
        .as_deref()
        .map(|cursor| Cursor::decode(cursor, scope, matches!(query, Query::Semantic(_))))
        .transpose()?;
    let index = match query {
        Query::List => Index::None,
        Query::Keyword(expression) => Index::Keyword(expression),
        // Acquire the read snapshot after the asynchronous model request.
        Query::Semantic(text) => {
            ensure_project(pool, project).await?;
            Index::Semantic(issue_embedding::get()?.query(text).await?)
        }
    };
    read_index(
        pool, project, page.limit, archived, &filters, scope, position, index, projection,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn read_index(
    pool: &SqlitePool,
    project: Uuid,
    limit: u32,
    archived: IssueArchiveFilter,
    filters: &IssueMechanicalFilters,
    scope: [u8; 32],
    position: Option<Position>,
    index: Index,
    projection: Projection<'_>,
) -> Result<Value, Error> {
    let mut tx = pool.begin().await?;
    ensure_project(&mut *tx, project).await?;
    let population = || select_population(project, archived, filters);
    let (total_count, archived_count, coverage) = counts(&mut tx, population, &index).await?;
    let mut select = population();
    match &index {
        Index::None => {
            select.push(", matches AS (SELECT p.id, NULL AS distance FROM population p)")
        }
        Index::Keyword(expression) => {
            select.push(", matches AS (SELECT p.id, NULL AS distance");
            keyword_matches(&mut select, expression);
            select.push(")")
        }
        Index::Semantic(vector) => {
            select.push(
                ", distances AS MATERIALIZED (SELECT p.id, c.source_kind, c.source_id, c.chunk_index,
                   vec_distance_cosine(c.embedding, ",
            );
            select.push_bind(vector.as_slice());
            select.push(") AS distance FROM population p");
            embedding_index_join(&mut select);
            select.push(
                " JOIN issue_embedding_chunks c ON c.issue_id=p.id),
                  ranked AS (
                    SELECT id, distance, source_kind, source_id,
                           row_number() OVER (PARTITION BY id
                             ORDER BY distance ASC NULLS LAST, source_kind, source_id, chunk_index) AS rank
                    FROM distances
                  ),
                  matches AS (SELECT id, distance, source_kind, source_id FROM ranked WHERE rank=1)",
            )
        }
    };
    select.push(
        " SELECT i.id,i.archived,i.simple_id,i.status_id,i.parent_issue_id,i.created_at,i.updated_at,
         coalesce(i.priority,'medium') AS priority,m.distance,",
    );
    let semantic = matches!(index, Index::Semantic(_));
    if semantic {
        select.push("m.source_kind,m.source_id,");
    } else {
        select.push(CREATED_TIME_KEY).push(" AS created_key,");
    }
    match projection {
        Projection::Remote(_) => select.push(
            "substr(i.title,1,500) AS title,length(i.title)>500 AS title_truncated,
             substr(s.name,1,100) AS status_name,
             (SELECT count(*) FROM local_workspace_links l JOIN workspaces w ON w.id=l.workspace_id
              WHERE l.issue_id=i.id AND l.project_id=i.project_id) AS workspace_count",
        ),
        Projection::Stdio(_) => select.push("i.title,s.name AS status_name"),
    };
    select.push(
        " FROM matches m JOIN local_issues i ON i.id=m.id
         LEFT JOIN local_project_statuses s ON s.id=i.status_id AND s.project_id=i.project_id",
    );
    if let Some(position) = position {
        match position {
            Position::CreatedAt(created_at, id) => {
                select
                    .push(" WHERE (")
                    .push(CREATED_TIME_KEY)
                    .push(",i.id) < (");
                select
                    .push_bind(created_at)
                    .push(",")
                    .push_bind(id)
                    .push(")");
            }
            Position::Distance(distance, id) => {
                select.push(" WHERE (m.distance,i.id) > (");
                select
                    .push_bind(f64::from_bits(distance))
                    .push(",")
                    .push_bind(id)
                    .push(")");
            }
        }
    }
    select.push(if semantic {
        " ORDER BY m.distance ASC,i.id ASC"
    } else {
        " ORDER BY created_key DESC,i.id DESC"
    });
    select.push(" LIMIT ").push_bind(i64::from(limit) + 1);
    let mut rows = select.build().fetch_all(&mut *tx).await?;
    tx.commit().await?;

    let has_more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next = if has_more {
        let row = rows.last().expect("validated positive limit");
        let id = row.try_get("id")?;
        let position = if semantic {
            Position::Distance(distance(row)?.to_bits(), id)
        } else {
            Position::CreatedAt(row.try_get("created_key")?, id)
        };
        Some(Cursor { scope, position }.encode())
    } else {
        None
    };
    let items = rows
        .iter()
        .map(|row| summary(row, project, &projection, semantic))
        .collect::<Result<Vec<_>, _>>()?;
    let mut result = json!({
        "total_count": total_count,
        "archived_count": archived_count,
        "archived": archived,
        "has_more": has_more,
        "next_cursor": next,
        "limit": limit,
        "observed_at": chrono::Utc::now(),
        "ui_origin": projection.ui_origin(),
        "consistency": "live; restart after concurrent edits, additions, deletions, or index changes",
    });
    if let Some((total, indexed)) = coverage {
        result["coverage"] = json!({
            "total_issues":total, "indexed_issues":indexed, "complete":total == indexed
        });
        if semantic && let Ok(service) = issue_embedding::get() {
            let state = if total == indexed {
                issue_embedding::EmbeddingState::Ready
            } else {
                service.state(false).0
            };
            result["coverage"]["state"] = json!(state);
        }
    }
    if matches!(projection, Projection::Stdio(_)) {
        result["project_id"] = json!(project);
        result["returned_count"] = json!(items.len());
        result["issues"] = json!(items);
    } else {
        result["items"] = json!(items);
    }
    Ok(result)
}

async fn ensure_project(
    executor: impl sqlx::SqliteExecutor<'_>,
    project: Uuid,
) -> Result<(), Error> {
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id=?)")
        .bind(project)
        .fetch_one(executor)
        .await?;
    if !exists {
        return Err(Error::Input(IssueQueryFailure::NotFound));
    }
    Ok(())
}

fn select_population(
    project: Uuid,
    archived: IssueArchiveFilter,
    filters: &IssueMechanicalFilters,
) -> QueryBuilder<Sqlite> {
    let mut query = QueryBuilder::new(
        "WITH population AS (SELECT i.id,i.archived FROM local_issues i WHERE i.project_id=",
    );
    query.push_bind(project);
    if let Some(archived) = archived.value() {
        query.push(" AND i.archived=").push_bind(archived);
    }
    crate::routes::local_remote::board_api::issue_filter::append_mechanical_predicates(
        &mut query, filters,
    );
    query.push(")");
    query
}

fn keyword_matches(select: &mut QueryBuilder<Sqlite>, expression: &str) {
    select.push(
        " FROM issue_search_fts f JOIN issue_search_keys k ON k.key=f.rowid
         JOIN population p ON p.id=k.issue_id WHERE issue_search_fts MATCH ",
    );
    select.push_bind(expression.to_owned());
}

fn embedding_index_join(select: &mut QueryBuilder<Sqlite>) {
    select.push(" JOIN issue_embedding_index e ON e.issue_id=p.id AND e.complete=1 AND e.model_fingerprint=");
    select.push_bind(issue_embedding::fingerprint());
}

type Counts = (i64, i64, Option<(i64, i64)>);

async fn counts(
    tx: &mut SqliteConnection,
    population: impl Fn() -> QueryBuilder<Sqlite>,
    index: &Index,
) -> Result<Counts, sqlx::Error> {
    let mut select = population();
    let coverage = match index {
        Index::None => None,
        Index::Keyword(_) => {
            select.push(
                " SELECT count(*),count(f.rowid) FROM population p
                 LEFT JOIN issue_search_keys k ON k.issue_id=p.id
                 LEFT JOIN issue_search_fts f ON f.rowid=k.key",
            );
            Some(select.build_query_as().fetch_one(&mut *tx).await?)
        }
        Index::Semantic(_) => {
            select.push(
                " SELECT count(*),count(e.issue_id),count(CASE WHEN p.archived THEN e.issue_id END)
                 FROM population p LEFT JOIN issue_embedding_index e ON e.issue_id=p.id
                 AND e.complete=1 AND e.model_fingerprint=",
            );
            select.push_bind(issue_embedding::fingerprint());
            let (total, indexed, archived): (i64, i64, i64) =
                select.build_query_as().fetch_one(tx).await?;
            return Ok((indexed, archived, Some((total, indexed))));
        }
    };
    let mut matches = population();
    matches.push(" SELECT count(*),count(CASE WHEN p.archived THEN 1 END)");
    match index {
        Index::Keyword(expression) => keyword_matches(&mut matches, expression),
        _ => {
            matches.push(" FROM population p");
        }
    }
    let (matched, archived) = matches.build_query_as().fetch_one(tx).await?;
    Ok((matched, archived, coverage))
}

fn summary(
    row: &SqliteRow,
    project: Uuid,
    projection: &Projection<'_>,
    semantic: bool,
) -> Result<Value, Error> {
    let id: Uuid = row.try_get("id")?;
    let base_url = projection.base_url().trim_end_matches('/');
    let mut item = json!({
        "id":id,
        "archived":row.try_get::<bool,_>("archived")?,
        "simple_id":row.try_get::<String,_>("simple_id")?,
        "title":row.try_get::<String,_>("title")?,
        "priority":row.try_get::<String,_>("priority")?,
        "url":format!("{base_url}/projects/{project}/issues/{id}"),
    });
    let status_id: Uuid = row.try_get("status_id")?;
    let status_name: Option<String> = row.try_get("status_name")?;
    match projection {
        Projection::Remote(_) => {
            item["status_id"] = json!(status_id);
            item["status_name"] = json!(status_name);
            item["revision"] = json!(row.try_get::<String, _>("updated_at")?);
            item["title_truncated"] = json!(row.try_get::<bool, _>("title_truncated")?);
            item["workspace_count"] = json!(row.try_get::<i64, _>("workspace_count")?);
        }
        Projection::Stdio(_) => {
            item["status"] = json!(status_name.unwrap_or_else(|| status_id.to_string()));
            item["parent_issue_id"] = json!(row.try_get::<Option<Uuid>, _>("parent_issue_id")?);
            for field in ["created_at", "updated_at"] {
                item[field] = json!(
                    row.try_get::<chrono::DateTime<chrono::Utc>, _>(field)?
                        .to_rfc3339()
                );
            }
            // The local Board has no Issue/PR join records.
            item["pull_request_count"] = json!(0);
            item["latest_pr_url"] = Value::Null;
            item["latest_pr_status"] = Value::Null;
        }
    }
    if semantic {
        item["distance"] = json!(distance(row)?);
        item["match_source"] = match DocumentSource::from_db(
            row.try_get("source_kind")?,
            row.try_get("source_id")?,
        )? {
            DocumentSource::Title => json!({"kind":"title"}),
            DocumentSource::Specification(id) => json!({"kind":"specification","version_id":id}),
            DocumentSource::Comment(id) => json!({"kind":"comment","comment_id":id}),
            DocumentSource::AcceptanceResult(id) => {
                json!({"kind":"acceptance_result","version_id":id})
            }
        };
    }
    Ok(item)
}

fn distance(row: &SqliteRow) -> Result<f64, Error> {
    row.try_get::<Option<f64>, _>("distance")?
        .filter(|distance| distance.is_finite())
        .ok_or(Error::InvalidDistance)
}
