//! Facts captured by the writer. A single publication after a successful commit
//! fans out to both external transports. No polling or historical reconstruction.
use std::sync::{Arc, LazyLock, Mutex, Weak};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{SqliteConnection, SqlitePool, sqlite::SqliteConnectOptions};
use uuid::Uuid;

use crate::models::workspace::Workspace;

/// One non-blocking handoff per committed batch. SQLite and network work
/// belongs to the bounded notification workers, never to the writer.
pub type DomainEventPublisher = Arc<dyn Fn(Vec<Event>) + Send + Sync>;

// Like ui_changes, keep publication scoped to the originating SQLx pool.
/// The notification runtime owns this registration through shutdown.
#[must_use]
pub struct Registration {
    options: Weak<SqliteConnectOptions>,
    publish: DomainEventPublisher,
}

static PUBLISHERS: LazyLock<Mutex<Vec<Weak<Registration>>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

pub fn register(pool: &SqlitePool, publish: DomainEventPublisher) -> Arc<Registration> {
    let registration = Arc::new(Registration {
        options: Arc::downgrade(&pool.connect_options()),
        publish,
    });
    let mut publishers = PUBLISHERS.lock().unwrap();
    publishers.retain(|p| p.strong_count() > 0);
    if publishers
        .iter()
        .filter_map(Weak::upgrade)
        .any(|p| p.options.ptr_eq(&registration.options))
    {
        drop(publishers);
        panic!("notification runtime already registered for this pool");
    }
    publishers.push(Arc::downgrade(&registration));
    registration
}

fn publisher(pool: &SqlitePool) -> Option<Arc<Registration>> {
    let key = Arc::downgrade(&pool.connect_options());
    PUBLISHERS
        .lock()
        .unwrap()
        .iter()
        .filter_map(Weak::upgrade)
        .find(|p| p.options.ptr_eq(&key))
}

pub fn enabled(pool: &SqlitePool) -> bool {
    publisher(pool).is_some()
}

pub fn publish(pool: &SqlitePool, events: Vec<Event>) {
    if !events.is_empty()
        && let Some(p) = publisher(pool)
    {
        (p.publish)(events);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Issue {
    pub project_id: Uuid,
    pub issue_id: Uuid,
    pub simple_id: String,
    pub status_id: Uuid,
    pub status: String,
    pub archived: bool,
    pub title: String,
}

impl Issue {
    pub fn status_change_from(self, previous_status_id: Uuid) -> Option<Event> {
        (self.status_id != previous_status_id)
            .then(|| Event::for_issue(self, Detail::IssueStatusChanged { previous_status_id }))
    }

    /// A generated card can also be selected as a source in a later merge.
    /// Use its provenance for automatic moves only, never for explicit edits.
    pub(crate) async fn internal_status_change_from(
        self,
        conn: &mut SqliteConnection,
        previous_status_id: Uuid,
    ) -> Option<Event> {
        let id = self.issue_id;
        let change = self.status_change_from(previous_status_id)?;
        let ordinary: bool = capture(
            sqlx::query_scalar(
                "SELECT NOT EXISTS(SELECT 1 FROM generated_issue_workspaces WHERE issue_id=?)",
            )
            .bind(id)
            .fetch_one(conn)
            .await,
        );
        ordinary.then_some(change)
    }
}

pub async fn issue(conn: &mut SqliteConnection, issue_id: Uuid) -> sqlx::Result<Option<Issue>> {
    sqlx::query_as(concat!(include_str!("issue_snapshot.sql"), " WHERE i.id=?"))
        .bind(issue_id)
        .fetch_optional(conn)
        .await
}

pub async fn workspace_issue(
    conn: &mut SqliteConnection,
    workspace_id: Uuid,
) -> sqlx::Result<Option<Issue>> {
    sqlx::query_as(concat!(
        include_str!("issue_snapshot.sql"),
        " JOIN local_workspace_links l ON i.id=l.issue_id AND i.project_id=l.project_id
         WHERE l.workspace_id=?"
    ))
    .bind(workspace_id)
    .fetch_optional(conn)
    .await
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Run {
    pub workspace_id: Uuid,
    pub session_id: Uuid,
    pub run_id: Uuid,
    pub run_attempt_id: Uuid,
    pub execution_mode: String,
    pub run_status: String,
}

/// Live delivery context for Push only. Never serialized into either public
/// payload or restored from a job. Native questions retain a single input ID.
#[derive(Debug, Default, Clone)]
pub enum QuestionSource {
    #[default]
    Blocking,
    NonBlocking,
    Batch(String),
}

// The same literals drive wire serialization, discovery, validation and settings.
macro_rules! details {
    ($($name:literal => $variant:ident $( { $($fields:tt)* } )?),+ $(,)?) => {
        pub const EVENT_NAMES: [&str; 19] = [$($name),+];
        #[derive(Debug, Clone, Serialize, Deserialize)]
        #[serde(tag="event_type")]
        pub enum Detail {
            $(#[serde(rename=$name)] $variant $( { $($fields)* } )?),+
        }
        impl Detail {
            pub fn name(&self) -> &'static str {
                match self { $(Self::$variant {..} => $name),+ }
            }
        }
    }
}

details! {
    "issue.created" => IssueCreated,
    "issue.updated" => IssueUpdated { changed_fields: Vec<String> },
    "issue.status_changed" => IssueStatusChanged { previous_status_id: Uuid },
    "issue.archived" => IssueArchived,
    "issue.comment_added" => IssueCommentAdded { comment_id: Uuid },
    "workspace.created" => WorkspaceCreated { workspace_id: Uuid },
    "workspace.archived" => WorkspaceArchived { workspace_id: Uuid },
    "session.created" => SessionCreated { workspace_id: Uuid, session_id: Uuid },
    "run.started" => RunStarted { #[serde(flatten)] run: Run },
    "run.succeeded" => RunSucceeded { #[serde(flatten)] run: Run },
    "run.failed" => RunFailed { #[serde(flatten)] run: Run },
    "run.cancelled" => RunCancelled { #[serde(flatten)] run: Run },
    "question.requested" => QuestionRequested { #[serde(flatten)] run: Run, kind:String, question_ids:Vec<String>, #[serde(skip)] source: QuestionSource },
    "question.answered" => QuestionAnswered { #[serde(flatten)] run: Run, kind:String, question_ids:Vec<String> },
    "question.expired" => QuestionExpired { #[serde(flatten)] run: Run, kind:String, question_ids:Vec<String> },
    "approval.requested" => ApprovalRequested { #[serde(flatten)] run:Run, kind:String, approval_id:String },
    "approval.resolved" => ApprovalResolved { #[serde(flatten)] run:Run, kind:String, approval_id:String, approved:bool },
    "auto_merge.succeeded" => AutoMergeSucceeded { auto_merge_id:Uuid, status:String, published:Option<bool>, needs_reconciliation:bool, source_issues:Vec<Issue> },
    "auto_merge.failed" => AutoMergeFailed { auto_merge_id:Uuid, status:String, published:Option<bool>, needs_reconciliation:bool, source_issues:Vec<Issue> },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub schema_version: u8,
    pub event_id: Uuid,
    pub occurred_at: DateTime<Utc>,
    pub project_id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<Issue>,
    #[serde(flatten)]
    pub detail: Detail,
}

impl Event {
    pub fn for_issue(issue: Issue, detail: Detail) -> Self {
        let project_id = issue.project_id;
        Self {
            issue: Some(issue),
            ..Self::new(project_id, detail)
        }
    }

    pub fn new(project_id: Uuid, detail: Detail) -> Self {
        Self {
            schema_version: 1,
            event_id: Uuid::new_v4(),
            occurred_at: Utc::now(),
            project_id,
            issue: None,
            detail,
        }
    }

    pub fn name(&self) -> &'static str {
        self.detail.name()
    }

    pub fn workspace_id(&self) -> Option<Uuid> {
        use Detail::*;
        match &self.detail {
            WorkspaceCreated { workspace_id }
            | WorkspaceArchived { workspace_id }
            | SessionCreated { workspace_id, .. } => Some(*workspace_id),
            RunStarted { run }
            | RunSucceeded { run }
            | RunFailed { run }
            | RunCancelled { run }
            | QuestionRequested { run, .. }
            | QuestionAnswered { run, .. }
            | QuestionExpired { run, .. }
            | ApprovalRequested { run, .. }
            | ApprovalResolved { run, .. } => Some(run.workspace_id),
            _ => None,
        }
    }

    pub fn matches_issue(&self, id: Uuid) -> bool {
        match &self.detail {
            Detail::AutoMergeSucceeded { source_issues, .. }
            | Detail::AutoMergeFailed { source_issues, .. } => source_issues
                .iter()
                .any(|i| i.project_id == self.project_id && i.issue_id == id),
            _ => self.issue.as_ref().is_some_and(|i| i.issue_id == id),
        }
    }

    pub fn mcp_payload(&self) -> serde_json::Value {
        let mut data =
            serde_json::to_value(self).expect("event contains only JSON-compatible types");
        if let Some(issue) = data.get_mut("issue").and_then(|i| i.as_object_mut()) {
            issue.remove("title");
        }
        if let Some(sources) = data.get_mut("source_issues").and_then(|i| i.as_array_mut()) {
            let project = serde_json::json!(self.project_id);
            sources.retain(|i| i["project_id"] == project);
            for issue in sources.iter_mut().filter_map(|i| i.as_object_mut()) {
                issue.remove("title");
            }
        }
        data
    }
}

#[derive(Clone, Debug)]
pub struct Scope {
    pub project_id: Uuid,
    pub issue: Option<Issue>,
}

impl Scope {
    pub fn event(&self, detail: Detail) -> Event {
        Event {
            issue: self.issue.clone(),
            ..Event::new(self.project_id, detail)
        }
    }
}

// Snapshot only unambiguous Project ownership. A historical integration
// can own a Workspace without a link, but a broken link is not optional.
pub async fn workspace_scope(conn: &mut SqliteConnection, id: Uuid) -> sqlx::Result<Option<Scope>> {
    let Some((Some(project_id), linked)) = Workspace::membership(conn, id).await? else {
        return Ok(None);
    };
    let issue = match linked {
        Some(id) => {
            let Some(item) = issue(conn, id)
                .await?
                .filter(|i| i.project_id == project_id)
            else {
                return Ok(None);
            };
            Some(item)
        }
        None => None,
    };
    Ok(Some(Scope { project_id, issue }))
}

/// Notification reads are best effort. Never propagate them into the owning
/// write transaction or create a partial notification on a read error.
pub fn capture<T: Default>(result: sqlx::Result<T>) -> T {
    result.unwrap_or_else(|_| {
        tracing::warn!("Could not capture outbound event snapshot");
        T::default()
    })
}

pub async fn for_workspace(
    pool: &SqlitePool,
    conn: &mut SqliteConnection,
    id: Uuid,
    detail: Detail,
) -> Vec<Event> {
    if !enabled(pool) {
        return vec![];
    }
    capture(workspace_scope(conn, id).await)
        .map(|s| s.event(detail))
        .into_iter()
        .collect()
}

pub async fn for_issue(
    pool: &SqlitePool,
    conn: &mut SqliteConnection,
    id: Uuid,
    details: impl IntoIterator<Item = Detail>,
) -> Vec<Event> {
    if !enabled(pool) {
        return vec![];
    }
    let Some(snapshot) = capture(issue(conn, id).await) else {
        return vec![];
    };
    let mut events = vec![];
    for detail in details {
        let event = Event::for_issue(snapshot.clone(), detail);
        // Issue archive and generated Issue creation can also emit Workspace
        // facts. The Issue alone does not prove the Workspace still belongs.
        if let Some(workspace) = event.workspace_id()
            && capture(Workspace::membership(conn, workspace).await)
                != Some((Some(snapshot.project_id), Some(id)))
        {
            continue;
        }
        events.push(event);
    }
    events
}

/// Compare the column of a source Issue moved to Done or a linked Issue
/// released by unlinking. Management card projections are internal.
pub async fn status_change(conn: &mut SqliteConnection, before: Option<Issue>) -> Vec<Event> {
    if let Some(old) = before
        && let Some(current) = capture(issue(conn, old.issue_id).await)
        && let Some(change) = current
            .internal_status_change_from(conn, old.status_id)
            .await
    {
        return vec![change];
    }
    vec![]
}

pub async fn linked_issue(
    pool: &SqlitePool,
    conn: &mut SqliteConnection,
    id: Uuid,
) -> Option<Issue> {
    if !enabled(pool) {
        return None;
    }
    capture(workspace_issue(conn, id).await)
}

/// Workspace-only UI invalidation. Compare the original Issue even when the
/// write changed its link, then publish only after commit and UI notification.
pub async fn commit_workspace_update(
    mut tx: sqlx::Transaction<'static, sqlx::Sqlite>,
    pool: &SqlitePool,
    before: Option<Issue>,
) -> sqlx::Result<()> {
    let events = status_change(&mut tx, before).await;
    crate::ui_changes::commit(tx, pool, crate::ui_changes::UiChange::Workspaces).await?;
    publish(pool, events);
    Ok(())
}
