mod model;

use std::{
    sync::{Arc, LazyLock, OnceLock},
    time::Duration,
};

use db::issue_embedding::{self as index, DocumentSource, EmbeddedDocument, EmbeddingIssue};
use model::Model;
use serde::Serialize;
use sqlx::SqlitePool;
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::timeout,
};
use tokio_util::sync::CancellationToken;
use ts_rs::TS;

pub(crate) fn fingerprint() -> &'static str {
    static FINGERPRINT: LazyLock<String> = LazyLock::new(model::fingerprint);
    &FINGERPRINT
}

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const RECHECK: Duration = Duration::from_secs(30);
const INITIAL_RETRY: Duration = Duration::from_secs(5);
const MAX_RETRY: Duration = Duration::from_secs(300);
const QUERY_CAPACITY: usize = 8;

static SERVICE: OnceLock<IssueEmbedding> = OnceLock::new();

#[derive(Debug, thiserror::Error)]
pub(crate) enum EmbeddingError {
    #[error("Semantic query must contain text and fit within 2048 tokens including special tokens")]
    InvalidQuery,
    #[error("Vector search is busy. Retry shortly")]
    Busy,
    #[error("Vector search is unavailable")]
    Unavailable,
    #[error("Embedding model error: {0}")]
    Model(String),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum EmbeddingState {
    Initializing,
    Indexing,
    Ready,
    Error,
    Regenerating,
}

#[derive(Debug, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddingStatus {
    #[ts(type = "number")]
    pub total_issues: i64,
    #[ts(type = "number")]
    pub indexed_issues: i64,
    pub state: EmbeddingState,
    pub error: Option<String>,
}

#[derive(Clone)]
enum Activity {
    Initializing,
    Available,
    Regenerating,
    IndexError,
    Failed(String),
}

type Reply<T> = oneshot::Sender<Result<T, EmbeddingError>>;

struct Query {
    text: String,
    reply: Reply<Vec<u8>>,
}

enum IndexWork {
    Split(
        Arc<EmbeddingIssue>,
        Reply<Vec<(DocumentSource, Vec<String>)>>,
    ),
    Chunk(String, Reply<Vec<u8>>),
}

struct Pause {
    entered: oneshot::Sender<()>,
    resume: oneshot::Receiver<()>,
}

#[derive(Clone)]
struct IndexInference {
    work: mpsc::Sender<IndexWork>,
    pause: mpsc::Sender<Pause>,
}

impl IndexInference {
    async fn vectors(
        &self,
        issue: Arc<EmbeddingIssue>,
    ) -> Result<Vec<EmbeddedDocument>, EmbeddingError> {
        let (reply, rx) = oneshot::channel();
        self.work
            .send(IndexWork::Split(issue, reply))
            .await
            .map_err(|_| EmbeddingError::Unavailable)?;
        let documents = rx.await.map_err(|_| EmbeddingError::Unavailable)??;
        let mut vectors = Vec::with_capacity(documents.len());
        for (source, chunks) in documents {
            let mut embeddings = Vec::with_capacity(chunks.len());
            for chunk in chunks {
                let (reply, rx) = oneshot::channel();
                self.work
                    .send(IndexWork::Chunk(chunk, reply))
                    .await
                    .map_err(|_| EmbeddingError::Unavailable)?;
                embeddings.push(rx.await.map_err(|_| EmbeddingError::Unavailable)??);
            }
            vectors.push(EmbeddedDocument {
                source,
                chunks: embeddings,
            });
        }
        Ok(vectors)
    }

    async fn pause(&self) -> Result<oneshot::Sender<()>, EmbeddingError> {
        let (entered, wait_entered) = oneshot::channel();
        let (resume, wait_resume) = oneshot::channel();
        self.pause
            .send(Pause {
                entered,
                resume: wait_resume,
            })
            .await
            .map_err(|_| EmbeddingError::Unavailable)?;
        wait_entered
            .await
            .map_err(|_| EmbeddingError::Unavailable)?;
        // Keeping this sender alive holds the model at the safe boundary.
        Ok(resume)
    }
}

pub(crate) struct IssueEmbedding {
    queries: mpsc::Sender<Query>,
    regenerations: mpsc::Sender<Reply<()>>,
    activity: watch::Receiver<Activity>,
}

pub(crate) fn get() -> Result<&'static IssueEmbedding, EmbeddingError> {
    SERVICE.get().ok_or(EmbeddingError::Unavailable)
}

pub fn start(pool: SqlitePool, shutdown: CancellationToken) {
    SERVICE.get_or_init(|| IssueEmbedding::spawn(pool, shutdown));
}

pub fn verify_packaged_model() -> anyhow::Result<()> {
    model::smoke()
}

pub(crate) fn packaged_files() -> anyhow::Result<Option<std::collections::BTreeMap<String, String>>>
{
    model::packaged_files()
}

impl IssueEmbedding {
    fn spawn(pool: SqlitePool, shutdown: CancellationToken) -> Self {
        let (activity, watch_activity) = watch::channel(Activity::Initializing);
        let (queries, query_rx) = mpsc::channel(QUERY_CAPACITY);
        let (work, work_rx) = mpsc::channel(1);
        let (pause, pause_rx) = mpsc::channel(1);
        let (regenerations, regeneration_rx) = mpsc::channel(1);
        let (ready, wait_ready) = oneshot::channel();
        let worker_shutdown = shutdown.clone();
        let runtime = tokio::runtime::Handle::current();
        let started = std::thread::Builder::new()
            .name("lvk-embedding".into())
            .spawn(move || {
                let model = start_model();
                let initialized = model.as_ref().map(|_| ()).map_err(ToString::to_string);
                if ready.send(initialized).is_ok()
                    && let Ok(model) = model
                {
                    runtime.block_on(run_inference(
                        model,
                        query_rx,
                        work_rx,
                        pause_rx,
                        worker_shutdown,
                    ));
                }
            });
        match started {
            Ok(_) => {
                tokio::spawn(async move {
                    match wait_ready.await {
                        Ok(Ok(())) => {
                            activity.send_replace(Activity::Available);
                            coordinate(
                                pool,
                                IndexInference { work, pause },
                                regeneration_rx,
                                activity,
                                shutdown,
                            )
                            .await;
                        }
                        Ok(Err(error)) => fail_initialization(&activity, error),
                        Err(_) => fail_initialization(
                            &activity,
                            "Embedding worker exited during initialization".into(),
                        ),
                    }
                });
            }
            Err(error) => fail_initialization(&activity, error.to_string()),
        }

        Self {
            queries,
            regenerations,
            activity: watch_activity,
        }
    }

    pub(crate) async fn query(&self, query: String) -> Result<Vec<u8>, EmbeddingError> {
        if query.trim().is_empty() {
            return Err(EmbeddingError::InvalidQuery);
        }
        self.check_worker()?;
        let (reply, rx) = oneshot::channel();
        enqueue(&self.queries, Query { text: query, reply })?;
        timeout(REQUEST_TIMEOUT, rx)
            .await
            .map_err(|_| EmbeddingError::Busy)?
            .map_err(|_| {
                self.check_worker()
                    .err()
                    .unwrap_or(EmbeddingError::Unavailable)
            })?
    }

    pub(crate) async fn status(
        &self,
        pool: &SqlitePool,
    ) -> Result<EmbeddingStatus, EmbeddingError> {
        let (total_issues, indexed_issues) = index::counts(pool, fingerprint()).await?;
        let (state, error) = self.state(total_issues == indexed_issues);
        Ok(EmbeddingStatus {
            total_issues,
            indexed_issues,
            state,
            error: error.map(str::to_owned),
        })
    }

    pub(crate) fn state(&self, complete: bool) -> (EmbeddingState, Option<&'static str>) {
        match &*self.activity.borrow() {
            Activity::Initializing => (EmbeddingState::Initializing, None),
            Activity::Available if complete => (EmbeddingState::Ready, None),
            Activity::Available => (EmbeddingState::Indexing, None),
            Activity::Regenerating => (EmbeddingState::Regenerating, None),
            Activity::IndexError => (EmbeddingState::Error, Some("indexing_failed")),
            Activity::Failed(_) => (EmbeddingState::Error, Some("initialization_failed")),
        }
    }

    pub(crate) async fn regenerate(&self) -> Result<(), EmbeddingError> {
        self.check_worker()?;
        if matches!(
            &*self.activity.borrow(),
            Activity::Initializing | Activity::Regenerating
        ) {
            return Err(EmbeddingError::Busy);
        }
        let (reply, rx) = oneshot::channel();
        enqueue(&self.regenerations, reply)?;
        rx.await.map_err(|_| EmbeddingError::Unavailable)?
    }

    fn check_worker(&self) -> Result<(), EmbeddingError> {
        if let Activity::Failed(error) = &*self.activity.borrow() {
            return Err(EmbeddingError::Model(error.clone()));
        }
        if self.queries.is_closed() {
            return Err(EmbeddingError::Unavailable);
        }
        Ok(())
    }
}

fn enqueue<T>(channel: &mpsc::Sender<T>, request: T) -> Result<(), EmbeddingError> {
    use mpsc::error::TrySendError;
    channel.try_send(request).map_err(|err| match err {
        TrySendError::Full(_) => EmbeddingError::Busy,
        TrySendError::Closed(_) => EmbeddingError::Unavailable,
    })
}

fn start_model() -> Result<Model, EmbeddingError> {
    let threads = match std::env::var("LVK_EMBEDDING_THREADS") {
        Err(std::env::VarError::NotPresent) => {
            let n = std::thread::available_parallelism().map_or(1, usize::from);
            (n / 4).clamp(1, 4)
        }
        value => parse_threads(value.as_deref().unwrap_or(""))?,
    };
    let mut model = Model::open(&model::asset_directory()?, threads)?;
    model.query("LVK")?;
    tracing::info!(threads, "Issue embedding model initialized");
    Ok(model)
}

fn parse_threads(value: &str) -> Result<usize, EmbeddingError> {
    value
        .parse::<i32>()
        .ok()
        .filter(|n| *n > 0)
        .map(|n| n as usize)
        .ok_or_else(|| {
            EmbeddingError::Model(
                "LVK_EMBEDDING_THREADS must be a positive integer in the ONNX Runtime thread range"
                    .into(),
            )
        })
}

fn fail_initialization(activity: &watch::Sender<Activity>, error: String) {
    tracing::error!(%error, "Issue embedding unavailable");
    activity.send_replace(Activity::Failed(error));
}

async fn run_inference(
    mut model: Model,
    mut queries: mpsc::Receiver<Query>,
    mut work: mpsc::Receiver<IndexWork>,
    mut pauses: mpsc::Receiver<Pause>,
    shutdown: CancellationToken,
) {
    loop {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => return,
            Some(Pause { entered, resume }) = pauses.recv() => {
                if entered.send(()).is_ok() {
                    tokio::select! {
                        () = shutdown.cancelled() => return,
                        _ = resume => {}
                    }
                }
            }
            Some(Query { text, reply }) = queries.recv() => {
                if !reply.is_closed() {
                    let _ = reply.send(model.query(&text));
                }
            }
            Some(job) = work.recv() => match job {
                IndexWork::Split(issue, reply) if !reply.is_closed() => {
                    let documents = issue
                        .documents_to_embed()
                        .map(|doc| model.chunks(&doc.text).map(|chunks| (doc.source, chunks)))
                        .collect();
                    let _ = reply.send(documents);
                }
                IndexWork::Chunk(text, reply) if !reply.is_closed() => {
                    let _ = reply.send(model.embed(&text));
                }
                _ => {}
            },
            else => return,
        }
    }
}

async fn reset(
    pool: &SqlitePool,
    inference: &IndexInference,
    activity: &watch::Sender<Activity>,
    reply: Reply<()>,
) {
    let previous = activity.send_replace(Activity::Regenerating);
    let result = async {
        let _hold = inference.pause().await?;
        index::clear(pool).await?;
        Ok(())
    }
    .await;
    if result.is_ok() {
        activity.send_replace(Activity::Available);
    } else {
        activity.send_replace(previous);
    }
    let _ = reply.send(result);
}

async fn coordinate(
    pool: SqlitePool,
    inference: IndexInference,
    mut resets: mpsc::Receiver<Reply<()>>,
    activity: watch::Sender<Activity>,
    shutdown: CancellationToken,
) {
    let mut changes = db::issue_search::subscribe(&pool);
    let mut retry = INITIAL_RETRY;
    let mut outdated_cleared = false;
    'scan: loop {
        changes.borrow_and_update();
        let mut after = None;
        let mut failed = false;
        if !outdated_cleared {
            match index::clear_outdated(&pool, fingerprint()).await {
                Ok(()) => outdated_cleared = true,
                Err(error) => {
                    tracing::warn!(%error, "Could not clear outdated issue embedding indices");
                    failed = true;
                }
            }
        }
        loop {
            let issue = tokio::select! {
                biased;
                () = shutdown.cancelled() => return,
                Some(reply) = resets.recv() => {
                    reset(&pool, &inference, &activity, reply).await;
                    continue 'scan;
                }
                result = index::pending(&pool, after, fingerprint()) => match result {
                    Ok(Some(issue)) => Arc::new(issue),
                    Ok(None) => break,
                    Err(error) => {
                        tracing::warn!(%error, "Could not scan for missing issue embeddings");
                        failed = true;
                        break;
                    }
                }
            };
            after = Some(issue.id);
            let result = tokio::select! {
                biased;
                () = shutdown.cancelled() => return,
                Some(reply) = resets.recv() => {
                    reset(&pool, &inference, &activity, reply).await;
                    continue 'scan;
                }
                result = inference.vectors(issue.clone()) => result,
            };
            // Save is completed before processing a reset. A reset during
            // inference drops the in-flight result, then pauses the model
            // before clearing the DB.
            let result = match result {
                Ok(vectors) => index::save_if_current(&pool, &issue, fingerprint(), &vectors)
                    .await
                    .map_err(EmbeddingError::from),
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                tracing::warn!(issue_id = %issue.id, %error, "Could not index issue embedding");
                failed = true;
                activity.send_replace(Activity::IndexError);
                if matches!(error, EmbeddingError::Unavailable) {
                    fail_initialization(&activity, "Embedding worker exited".into());
                    return;
                }
            }
        }

        let delay = if failed {
            activity.send_replace(Activity::IndexError);
            let delay = retry;
            retry = (retry * 2).min(MAX_RETRY);
            delay
        } else {
            activity.send_replace(Activity::Available);
            retry = INITIAL_RETRY;
            RECHECK
        };
        tokio::select! {
            biased;
            () = shutdown.cancelled() => return,
            Some(reply) = resets.recv() => reset(&pool, &inference, &activity, reply).await,
            _ = changes.changed(), if !failed => {},
            () = tokio::time::sleep(delay) => {},
        }
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    #[test]
    fn thread_override_and_query_queue_have_explicit_limits() {
        assert_eq!(parse_threads("4").unwrap(), 4);
        for value in ["0", "-1", "1.5", "a", "", "2147483648"] {
            assert!(parse_threads(value).is_err());
        }
        let (tx, rx) = mpsc::channel(QUERY_CAPACITY);
        for _ in 0..QUERY_CAPACITY {
            assert!(enqueue(&tx, ()).is_ok());
        }
        assert!(matches!(enqueue(&tx, ()), Err(EmbeddingError::Busy)));
        drop(rx);
        assert!(matches!(enqueue(&tx, ()), Err(EmbeddingError::Unavailable)));
    }

    #[tokio::test]
    async fn regeneration_discards_inflight_index_at_the_model_boundary() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE local_issues (id BLOB NOT NULL PRIMARY KEY, title TEXT NOT NULL, description TEXT)")
            .execute(&pool).await.unwrap();
        sqlx::raw_sql(include_str!(
            "../../db/migrations/20261127000000_issue_search_fts.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(include_str!(
            "../../db/migrations/20261127000001_issue_embeddings.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(include_str!(
            "../../db/migrations/20261111220000_issue_versions.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("CREATE TABLE local_issue_comments (
            id BLOB PRIMARY KEY, issue_id BLOB NOT NULL REFERENCES local_issues(id) ON DELETE CASCADE,
            message TEXT NOT NULL
        )")
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(include_str!(
            "../../db/migrations/20261130000000_issue_embedding_sources.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(include_str!(
            "../../db/migrations/20261203000000_issue_acceptance_records.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        let incomplete = Uuid::from_u128(1);
        let complete = Uuid::from_u128(2);
        sqlx::query("INSERT INTO local_issues (id,title,description) VALUES (?,'pending','old text'),(?,'completed','existing vectors')")
            .bind(incomplete).bind(complete).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO issue_embedding_index (issue_id,content_hash,model_fingerprint) VALUES (?,zeroblob(32),?)")
            .bind(complete)
            .bind(fingerprint())
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO issue_embedding_chunks (issue_id,chunk_index,embedding) VALUES (?,0,zeroblob(1536))")
            .bind(complete)
            .execute(&pool)
            .await
            .unwrap();

        let (work, mut jobs) = mpsc::channel(1);
        let (pause, mut pauses) = mpsc::channel(1);
        let (resets, reset_requests) = mpsc::channel(1);
        let (activity, state) = watch::channel(Activity::Available);
        let shutdown = CancellationToken::new();
        let coordinator = tokio::spawn(coordinate(
            pool.clone(),
            IndexInference { work, pause },
            reset_requests,
            activity,
            shutdown.clone(),
        ));

        timeout(Duration::from_secs(5), async {
            let Some(IndexWork::Split(issue, reply)) = jobs.recv().await else {
                panic!("expected first Issue");
            };
            assert_eq!(issue.id, incomplete);
            reply.send(Ok(vec![(DocumentSource::Title, vec!["pending".into()])])).unwrap();
            let Some(IndexWork::Chunk(_, obsolete)) = jobs.recv().await else {
                panic!("expected in-flight chunk");
            };
            // The worker owns only the inputs while the write can complete.
            sqlx::query("UPDATE issue_versions SET description='new text' WHERE id=(SELECT current_version_id FROM local_issues WHERE id=?)")
                .bind(incomplete)
                .execute(&pool)
                .await
                .unwrap();
            let (reply, mut done) = oneshot::channel();
            resets.send(reply).await.unwrap();
            let Pause { entered, resume } = pauses.recv().await.unwrap();
            assert!(matches!(&*state.borrow(), Activity::Regenerating));
            assert!(obsolete.is_closed());
            assert!(matches!(
                done.try_recv(),
                Err(oneshot::error::TryRecvError::Empty)
            ));
            assert_eq!(index::counts(&pool, fingerprint()).await.unwrap(), (2, 1));

            entered.send(()).unwrap();
            done.await.unwrap().unwrap();
            let _ = resume.await; // Resume sender drops after deletion commits.
            assert_eq!(index::counts(&pool, fingerprint()).await.unwrap(), (2, 0));
            let Some(IndexWork::Split(issue, _)) = jobs.recv().await else {
                panic!("expected fresh Issue");
            };
            assert_eq!(issue.id, incomplete);
            assert!(issue.documents_to_embed().any(|doc| doc.text == "new text"));
        })
        .await
        .unwrap();

        shutdown.cancel();
        coordinator.await.unwrap();
        pool.close().await;
    }
}
