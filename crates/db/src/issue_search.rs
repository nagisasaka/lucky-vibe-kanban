//! Synchronous FTS writes and bounded repair of missing Issue search rows.

use std::{fmt::Write, time::Duration};

use sqlx::{Sqlite, SqliteConnection, SqlitePool, Transaction};
use tokio::sync::watch;
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use crate::ui_changes::{self, UiChange};

#[cfg(test)]
mod tests;

const BATCH_SIZE: i64 = 8;
const RESCAN_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum KeywordError {
    #[error("Keyword search requires at least one search term")]
    Empty,
    #[error("Keyword {position} must contain at least two Unicode code points after normalization")]
    TooShort { position: usize },
}

/// Per-code-point lowercasing keeps a substring independent of its surroundings.
fn normalized_chars(text: &str) -> impl Iterator<Item = char> + '_ {
    text.nfc().flat_map(char::to_lowercase)
}

/// Encode normalized Unicode code points as adjacent, fixed-width ASCII pairs.
pub(crate) fn bigrams(text: &str) -> String {
    let mut chars = normalized_chars(text);
    let Some(mut previous) = chars.next() else {
        return String::new();
    };
    let mut encoded = String::new();
    for current in chars {
        if !encoded.is_empty() {
            encoded.push(' ');
        }
        write!(encoded, "{:06x}{:06x}", previous as u32, current as u32)
            .expect("writing to String is infallible");
        previous = current;
    }
    encoded
}

/// Encode each literal as a single FTS5 phrase, preserving order and adjacency.
pub fn keyword_match(terms: &[String], any: bool) -> Result<String, KeywordError> {
    if terms.is_empty() {
        return Err(KeywordError::Empty);
    }
    let phrases = terms
        .iter()
        .enumerate()
        .map(|(index, term)| {
            let encoded = bigrams(term);
            if encoded.is_empty() {
                return Err(KeywordError::TooShort {
                    position: index + 1,
                });
            }
            Ok(format!("\"{encoded}\""))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(phrases.join(if any { " OR " } else { " AND " }))
}

#[derive(sqlx::FromRow)]
struct Source {
    key: i64,
    issue_id: Uuid,
    title: String,
    description: Option<String>,
    version_id: Option<Uuid>,
    acceptance_criteria: Option<String>,
    acceptance_result: Option<String>,
}

struct EncodedSource {
    source: Source,
    title: String,
    description: String,
}

impl Source {
    fn encode(self) -> EncodedSource {
        EncodedSource {
            title: bigrams(&self.title),
            // A token outside the bigram alphabet separates fields, so a
            // phrase cannot match across two independently authored sections.
            description: [
                self.description.as_deref(),
                self.acceptance_criteria.as_deref(),
                self.acceptance_result.as_deref(),
            ]
            .into_iter()
            .flatten()
            .map(bigrams)
            .filter(|field| !field.is_empty())
            .collect::<Vec<_>>()
            .join(" g "),
            source: self,
        }
    }
}

impl EncodedSource {
    /// The caller can already own a write transaction, or let this single
    /// INSERT use its own. In either case, test the current source inside it.
    async fn write(self, conn: &mut SqliteConnection) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO issue_search_fts(rowid, title, description)
             SELECT k.key, ?, ?
             FROM issue_search_keys k JOIN local_issues i ON i.id = k.issue_id
             LEFT JOIN issue_versions v ON v.id = i.current_version_id AND v.issue_id = i.id
             WHERE k.key = ? AND k.issue_id = ? AND i.title IS ? AND i.description IS ?
               AND i.current_version_id IS ? AND v.acceptance_criteria IS ?
               AND v.acceptance_result IS ?
               AND NOT EXISTS (SELECT 1 FROM issue_search_fts f WHERE f.rowid = k.key)",
        )
        .bind(self.title)
        .bind(self.description)
        .bind(self.source.key)
        .bind(self.source.issue_id)
        .bind(self.source.title)
        .bind(self.source.description)
        .bind(self.source.version_id)
        .bind(self.source.acceptance_criteria)
        .bind(self.source.acceptance_result)
        .execute(conn)
        .await?;
        Ok(())
    }
}

/// Sync a new or text-changed Issue before committing the caller's transaction.
pub async fn sync(conn: &mut SqliteConnection, issue_id: Uuid) -> Result<(), sqlx::Error> {
    let source: Source = sqlx::query_as(
        "SELECT k.key, k.issue_id, i.title, i.description, i.current_version_id AS version_id,
                v.acceptance_criteria, v.acceptance_result
         FROM issue_search_keys k JOIN local_issues i ON i.id = k.issue_id
         LEFT JOIN issue_versions v ON v.id = i.current_version_id AND v.issue_id = i.id
         WHERE k.issue_id = ?",
    )
    .bind(issue_id)
    .fetch_one(&mut *conn)
    .await?;
    source.encode().write(conn).await
}

/// Both search indexers observe committed changes to the Issue corpus.
pub fn subscribe(pool: &SqlitePool) -> watch::Receiver<()> {
    ui_changes::subscribe(pool, UiChange::IssueSearch)
}

pub fn notify(pool: &SqlitePool) {
    ui_changes::notify(pool, UiChange::IssueSearch);
}

pub async fn commit(
    tx: Transaction<'static, Sqlite>,
    pool: &SqlitePool,
) -> Result<(), sqlx::Error> {
    ui_changes::commit(tx, pool, UiChange::IssueSearch).await
}

async fn missing_batch(pool: &SqlitePool, after: i64) -> Result<Vec<Source>, sqlx::Error> {
    sqlx::query_as(
        "SELECT missing.key, missing.issue_id, i.title, i.description,
                i.current_version_id AS version_id, v.acceptance_criteria, v.acceptance_result
         FROM (
             SELECT k.key, k.issue_id FROM issue_search_keys k
             WHERE k.key > ?
               AND NOT EXISTS (SELECT 1 FROM issue_search_fts f WHERE f.rowid = k.key)
             ORDER BY k.key LIMIT ?
         ) missing JOIN local_issues i ON i.id = missing.issue_id
         LEFT JOIN issue_versions v ON v.id = i.current_version_id AND v.issue_id = i.id
         ORDER BY missing.key",
    )
    .bind(after)
    .bind(BATCH_SIZE)
    .fetch_all(pool)
    .await
}

async fn repair_pass(pool: &SqlitePool) -> anyhow::Result<bool> {
    let mut after = 0;
    let mut had_errors = false;
    loop {
        let batch = missing_batch(pool, after).await?;
        let Some(last) = batch.last() else {
            return Ok(had_errors);
        };
        // Advance even if writing one row fails. The next pass retries it.
        after = last.key;
        for source in batch {
            let issue_id = source.issue_id;
            // Encoded text can be several times larger than the source. Keep
            // only one encoded Issue in memory and no writer during encoding.
            let entry = tokio::task::spawn_blocking(move || source.encode()).await?;
            let mut conn = pool.acquire().await?;
            if let Err(error) = entry.write(&mut conn).await {
                had_errors = true;
                tracing::warn!(%issue_id, %error, "Issue keyword index repair failed");
            }
        }
    }
}

/// Run independently of model initialization and inference. Notifications are
/// wakeups only. Polling covers out-of-band changes and interrupted notifications.
pub async fn backfill(pool: SqlitePool) {
    backfill_with_interval(&pool, RESCAN_INTERVAL).await;
}

async fn backfill_with_interval(pool: &SqlitePool, interval: Duration) {
    let mut changes = subscribe(pool);
    while !pool.is_closed() {
        changes.borrow_and_update();
        match repair_pass(pool).await {
            Ok(false) => {
                tokio::select! {
                    _ = changes.changed() => {}
                    _ = tokio::time::sleep(interval) => {}
                }
                continue;
            }
            Ok(true) => {}
            Err(error) => {
                tracing::warn!(%error, "Issue keyword index scan failed");
            }
        }
        if pool.is_closed() {
            return;
        }
        // A broken row should not be retried on every edit elsewhere.
        tokio::time::sleep(interval).await;
    }
}
