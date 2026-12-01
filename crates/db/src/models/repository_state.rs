//! Final Manifests and Wiki/integration operational state in the instance DB.
//! Recovery inputs remain files in protected, volume-backed managed tmp.
mod coding_runs;
mod manifests;
use std::{io, ops::Deref, path::Path};

use sqlx::{Connection, SqliteConnection, SqlitePool};
use utils::{
    git_record_paths::GitRecordPaths,
    repository_memory::{
        self as files, MemoryIntegration, RepositoryMemoryRun, RepositoryMemoryState,
        WikiPublication, WikiReconciliationReceipt,
    },
};
use uuid::Uuid;

use super::{repo::Repo, workspace::Workspace, workspace_repo::WorkspaceRepo};

#[derive(Debug, Clone)]
pub struct RepositoryMemoryStore {
    files: files::RepositoryMemoryStore,
    pool: SqlitePool,
    repository_id: Uuid,
    fixture: bool,
}

impl Deref for RepositoryMemoryStore {
    type Target = files::RepositoryMemoryStore;
    fn deref(&self) -> &Self::Target {
        &self.files
    }
}

fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

impl RepositoryMemoryStore {
    pub fn for_repository(pool: &SqlitePool, name: &str, id: Uuid) -> io::Result<Self> {
        Ok(Self {
            files: files::RepositoryMemoryStore::for_repository(name, id)?,
            pool: pool.clone(),
            repository_id: id,
            fixture: false,
        })
    }

    pub async fn existing_for_repository(
        pool: &SqlitePool,
        name: &str,
        id: Uuid,
    ) -> io::Result<Option<Self>> {
        Self::read_only_configured_for_repository(pool, name, id)
            .await?
            .map(|_| Self::for_repository(pool, name, id))
            .transpose()
    }

    pub async fn read_only_configured_for_repository(
        pool: &SqlitePool,
        _name: &str,
        id: Uuid,
    ) -> io::Result<Option<Self>> {
        let configured: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM repository_wiki_state WHERE repository_id=?)",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .map_err(invalid)?;
        if !configured {
            return Ok(None);
        }
        let files = files::RepositoryMemoryStore::paths_for_repository(id);
        Ok(Some(Self {
            files,
            pool: pool.clone(),
            repository_id: id,
            fixture: false,
        }))
    }

    /// Isolated fixtures only: never resolves the instance DB or a live Repo.
    pub fn at_artifacts(persistent: &Path) -> io::Result<Self> {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_lazy_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(persistent.join("memory-fixture.sqlite"))
                    .create_if_missing(true),
            );
        Ok(Self {
            files: files::RepositoryMemoryStore::at_artifacts(persistent)?,
            pool,
            repository_id: Uuid::nil(),
            fixture: true,
        })
    }

    pub fn with_artifacts(
        pool: &SqlitePool,
        id: Uuid,
        files: files::RepositoryMemoryStore,
    ) -> Self {
        Self {
            files,
            pool: pool.clone(),
            repository_id: id,
            fixture: false,
        }
    }

    /// Resolve known roots only for a fresh Git projection. Recovery of a
    /// frozen source message needs neither the live Workspace nor these paths.
    pub async fn source_git_paths(&self, run: &RepositoryMemoryRun) -> io::Result<GitRecordPaths> {
        let mut paths = GitRecordPaths::default();
        paths.add_repository(&run.repository_path, run.repository_id, run.repository_id);
        if self.fixture {
            return Ok(paths);
        }
        if let Some(repo) = Repo::find_by_id(&self.pool, run.repository_id)
            .await
            .map_err(invalid)?
        {
            paths.add_repository(&repo.path, repo.id, run.repository_id);
        }
        let repos = WorkspaceRepo::find_repos_for_workspace(&self.pool, run.workspace_id)
            .await
            .map_err(invalid)?;
        let workspace = Workspace::find_by_id(&self.pool, run.workspace_id)
            .await
            .map_err(invalid)?;
        let root = workspace
            .as_ref()
            .filter(|w| !w.is_direct_folder() && !w.worktree_deleted)
            .and_then(|w| w.container_ref.as_deref())
            .map(Path::new)
            .filter(|root| {
                repos.iter().any(|repo| {
                    repo.id == run.repository_id && repo.worktree_dir(root) == run.repository_path
                })
            });
        if let Some(root) = root {
            paths.add_workspace(root);
        }
        for repo in repos.iter().filter(|repo| repo.id != run.repository_id) {
            paths.add_repository(&repo.path, repo.id, run.repository_id);
            if let Some(root) = root {
                paths.add_repository(&repo.worktree_dir(root), repo.id, run.repository_id);
            }
        }
        Ok(paths)
    }

    async fn connection(&self) -> io::Result<sqlx::pool::PoolConnection<sqlx::Sqlite>> {
        let mut conn = self.pool.acquire().await.map_err(invalid)?;
        if self.fixture {
            let schema = format!(
                "{}\n{}\n{}",
                include_str!("../../migrations/20261106140000_repository_operational_state.sql"),
                include_str!("../../migrations/20261116000000_change_manifests.sql"),
                include_str!("../../migrations/20261117000000_repository_coding_runs.sql")
            )
            .replace("CREATE TABLE ", "CREATE TABLE IF NOT EXISTS ")
            .replace("CREATE INDEX ", "CREATE INDEX IF NOT EXISTS ");
            for statement in schema.split(';').filter(|s| !s.trim().is_empty()) {
                // Statements come only from the embedded fixture migrations above.
                sqlx::query(sqlx::AssertSqlSafe(statement.to_owned()))
                    .execute(&mut *conn)
                    .await
                    .map_err(invalid)?;
            }
        }
        Ok(conn)
    }

    pub async fn state_on(
        conn: &mut SqliteConnection,
        id: Uuid,
    ) -> io::Result<Option<RepositoryMemoryState>> {
        let json: Option<String> =
            sqlx::query_scalar("SELECT payload FROM repository_wiki_state WHERE repository_id=?")
                .bind(id)
                .fetch_optional(conn)
                .await
                .map_err(invalid)?;
        json.map(|json| {
            let value: RepositoryMemoryState = serde_json::from_str(&json).map_err(invalid)?;
            if value.version != 1 {
                return Err(invalid("Unsupported repository state version"));
            }
            Ok(value)
        })
        .transpose()
    }

    pub async fn state(&self) -> io::Result<RepositoryMemoryState> {
        Self::state_on(&mut *self.connection().await?, self.repository_id)
            .await
            .map(|value| value.unwrap_or_default())
    }

    pub async fn initialize_defaults(&self, target: Option<String>) -> io::Result<()> {
        let _lock = self.try_lock()?;
        let mut conn = self.connection().await?;
        sqlx::query("INSERT INTO repository_wiki_state(repository_id,payload) VALUES(?,?) ON CONFLICT(repository_id) DO NOTHING").bind(self.repository_id).bind(serde_json::to_string(&RepositoryMemoryState::enabled_defaults(target)).map_err(invalid)?).execute(&mut *conn).await.map_err(invalid)?;
        Ok(())
    }

    pub async fn save_state(&self, state: &RepositoryMemoryState) -> io::Result<()> {
        self.save_reconciliation(state, &[]).await
    }

    pub async fn save_reconciliation(
        &self,
        state: &RepositoryMemoryState,
        receipts: &[WikiReconciliationReceipt],
    ) -> io::Result<()> {
        let mut conn = self.connection().await?;
        let mut tx = conn.begin_with("BEGIN IMMEDIATE").await.map_err(invalid)?;
        self.save_reconciliation_on(&mut tx, state, receipts)
            .await?;
        tx.commit().await.map_err(invalid)
    }

    pub async fn save_reconciliation_on(
        &self,
        conn: &mut SqliteConnection,
        state: &RepositoryMemoryState,
        receipts: &[WikiReconciliationReceipt],
    ) -> io::Result<()> {
        if state.version != 1 {
            return Err(invalid("Unsupported repository state version"));
        }
        for receipt in receipts {
            self.validate_receipt_on(conn, receipt).await?;
            self.save_on(
                conn,
                "repository_wiki_receipts",
                receipt.event_id,
                receipt,
                true,
            )
            .await?;
        }
        let json = serde_json::to_string(state).map_err(invalid)?;
        if json.len() > 128 * 1024 {
            return Err(invalid("Operational state is too large"));
        }
        sqlx::query("INSERT INTO repository_wiki_state(repository_id,payload) VALUES(?,?) ON CONFLICT(repository_id) DO UPDATE SET payload=excluded.payload").bind(self.repository_id).bind(json).execute(conn).await.map_err(invalid)?;
        Ok(())
    }

    // These private helpers receive only fixed repository_* table names from
    // this module. Record identifiers and JSON payloads always remain bound.
    async fn get<T: serde::de::DeserializeOwned>(
        &self,
        table: &str,
        id: Uuid,
    ) -> io::Result<Option<T>> {
        let json: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT payload FROM {table} WHERE repository_id=? AND id=?"
        )))
        .bind(self.repository_id)
        .bind(id)
        .fetch_optional(&mut *self.connection().await?)
        .await
        .map_err(invalid)?;
        json.map(|json| serde_json::from_str(&json).map_err(invalid))
            .transpose()
    }

    async fn save_on<T: serde::Serialize>(
        &self,
        conn: &mut SqliteConnection,
        table: &str,
        id: Uuid,
        value: &T,
        replace: bool,
    ) -> io::Result<()> {
        let json = serde_json::to_string(value).map_err(invalid)?;
        if json.len() > 128 * 1024 {
            return Err(invalid("Operational record is too large"));
        }
        if !replace {
            let old: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT payload FROM {table} WHERE repository_id=? AND id=?"
            )))
            .bind(self.repository_id)
            .bind(id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(invalid)?;
            if let Some(old) = old {
                if old == json {
                    return Ok(());
                }
                return Err(invalid(
                    "Frozen Wiki publication conflicts with existing record",
                ));
            }
        }
        sqlx::query(sqlx::AssertSqlSafe(format!("INSERT INTO {table}(repository_id,id,payload) VALUES(?,?,?) ON CONFLICT(repository_id,id) DO UPDATE SET payload=excluded.payload"))).bind(self.repository_id).bind(id).bind(json).execute(conn).await.map_err(invalid)?;
        Ok(())
    }

    async fn save<T: serde::Serialize>(
        &self,
        table: &str,
        id: Uuid,
        value: &T,
        replace: bool,
    ) -> io::Result<()> {
        let mut conn = self.connection().await?;
        let mut tx = conn.begin_with("BEGIN IMMEDIATE").await.map_err(invalid)?;
        self.save_on(&mut tx, table, id, value, replace).await?;
        tx.commit().await.map_err(invalid)
    }

    pub async fn integrations(&self) -> io::Result<Vec<MemoryIntegration>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT payload FROM repository_integrations WHERE repository_id=? ORDER BY id",
        )
        .bind(self.repository_id)
        .fetch_all(&mut *self.connection().await?)
        .await
        .map_err(invalid)?;
        rows.into_iter()
            .map(|json| serde_json::from_str(&json).map_err(invalid))
            .collect()
    }
    pub async fn save_integration(&self, value: &MemoryIntegration) -> io::Result<()> {
        self.save("repository_integrations", value.id, value, true)
            .await
    }
    pub async fn publication(&self, id: Uuid) -> io::Result<Option<WikiPublication>> {
        let value: Option<WikiPublication> = self.get("repository_wiki_publications", id).await?;
        if value.as_ref().is_some_and(|value| value.run_id != id) {
            return Err(invalid("Publication identity mismatch"));
        }
        Ok(value)
    }
    pub async fn save_publication(&self, value: &WikiPublication) -> io::Result<()> {
        files::validate_publication(value)?;
        self.save("repository_wiki_publications", value.run_id, value, false)
            .await
    }
    pub async fn receipt(&self, id: Uuid) -> io::Result<Option<WikiReconciliationReceipt>> {
        let value: Option<WikiReconciliationReceipt> =
            self.get("repository_wiki_receipts", id).await?;
        if value.as_ref().is_some_and(|value| value.event_id != id) {
            return Err(invalid("Receipt identity mismatch"));
        }
        Ok(value)
    }
    pub async fn acknowledge(&self, value: &WikiReconciliationReceipt) -> io::Result<()> {
        let mut conn = self.connection().await?;
        let mut tx = conn.begin_with("BEGIN IMMEDIATE").await.map_err(invalid)?;
        self.validate_receipt_on(&mut tx, value).await?;
        self.save_on(
            &mut tx,
            "repository_wiki_receipts",
            value.event_id,
            value,
            true,
        )
        .await?;
        tx.commit().await.map_err(invalid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn new_repository_memory_is_enabled_without_starting_maintenance_and_preserves_opt_out() {
        let temp = tempfile::tempdir().unwrap();
        let store = RepositoryMemoryStore::at_artifacts(temp.path()).unwrap();
        store
            .initialize_defaults(Some("main".into()))
            .await
            .unwrap();
        let state = store.state().await.unwrap();
        assert!(state.enabled);
        assert_eq!(state.target_branch.as_deref(), Some("main"));
        assert!(state.active_run_id.is_none());
        assert!(state.last_success.is_none());
        let opted_out = RepositoryMemoryState {
            target_branch: Some("custom".into()),
            ..Default::default()
        };
        store.save_state(&opted_out).await.unwrap();
        store
            .initialize_defaults(Some("main".into()))
            .await
            .unwrap();
        let state = store.state().await.unwrap();
        assert!(!state.enabled);
        assert_eq!(state.target_branch.as_deref(), Some("custom"));
    }

    #[tokio::test]
    async fn operational_state_is_atomic_and_durable() {
        use utils::repository_memory::{
            ChangeManifest, ReconciliationResult, RepositoryWikiStatus, SemanticChanges,
        };
        let temp = tempfile::tempdir().unwrap();
        let files = files::RepositoryMemoryStore::at_artifacts(temp.path()).unwrap();
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(temp.path().join("fixture.sqlite"))
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        crate::run_migrations(&pool).await.unwrap();
        let repo = Uuid::new_v4();
        sqlx::query("INSERT INTO repos(id,path,name,display_name) VALUES(?,?,'fixture','Fixture')")
            .bind(repo)
            .bind(temp.path().to_string_lossy().as_ref())
            .execute(&pool)
            .await
            .unwrap();
        let event = ChangeManifest {
            version: 1,
            event_id: Uuid::new_v4(),
            repository_id: repo,
            workspace_id: Uuid::new_v4(),
            task_id: None,
            created_at: chrono::Utc::now(),
            base_commit: "a".repeat(40),
            source_commit: "b".repeat(40),
            target_branch: Some("main".into()),
            changed_paths: vec!["source.rs".into()],
            semantics: SemanticChanges {
                goal: "Preserve development intent".into(),
                summary: "fix: fixture".into(),
                ..Default::default()
            },
        };
        let state = RepositoryMemoryState::enabled_defaults(Some("main".into()));
        let integration = MemoryIntegration {
            id: Uuid::new_v4(),
            event_ids: vec![event.event_id],
            target_branch: "main".into(),
            before_commit: event.base_commit.clone(),
            integrated_commit: None,
            source_error: None,
        };
        let publication = WikiPublication {
            quality_warnings: Vec::new(),
            run_id: Uuid::new_v4(),
            source_commit: event.source_commit.clone(),
            target_branch: "main".into(),
            maintenance_commit: Some("c".repeat(40)),
            no_op: false,
        };
        let receipt = WikiReconciliationReceipt {
            event_id: event.event_id,
            reconciled_at: chrono::Utc::now(),
            target_commit: event.source_commit.clone(),
            wiki_commit: None,
            result: ReconciliationResult::Failed,
            error: Some("retry needed".into()),
        };
        let store = RepositoryMemoryStore::with_artifacts(&pool, repo, files);
        store.publish_event(&event).await.unwrap();
        store.save_state(&state).await.unwrap();
        store.save_integration(&integration).await.unwrap();
        store.save_publication(&publication).await.unwrap();
        store.acknowledge(&receipt).await.unwrap();
        assert_eq!(
            serde_json::to_value(&store.integrations().await.unwrap()[0]).unwrap(),
            serde_json::to_value(&integration).unwrap()
        );
        // Retrying the same publication is idempotent; changing it is rejected.
        store.save_publication(&publication).await.unwrap();
        let mut conflicting = publication.clone();
        conflicting.no_op = true;
        assert!(store.save_publication(&conflicting).await.is_err());
        // Receipt and completed Wiki state are one transaction.
        let mut completed = state.clone();
        completed.status = RepositoryWikiStatus::Current;
        let mut success = receipt.clone();
        success.result = ReconciliationResult::NoOp;
        success.error = None;
        sqlx::query("CREATE TRIGGER fail_completion BEFORE UPDATE ON repository_wiki_state BEGIN SELECT RAISE(ABORT,'fixture interruption'); END").execute(&pool).await.unwrap();
        assert!(
            store
                .save_reconciliation(&completed, std::slice::from_ref(&success))
                .await
                .is_err()
        );
        assert_eq!(
            store.receipt(event.event_id).await.unwrap().unwrap().result,
            ReconciliationResult::Failed
        );
        sqlx::query("DROP TRIGGER fail_completion")
            .execute(&pool)
            .await
            .unwrap();
        store
            .save_reconciliation(&completed, &[success])
            .await
            .unwrap();
        assert_eq!(
            store.receipt(event.event_id).await.unwrap().unwrap().result,
            ReconciliationResult::NoOp
        );
        pool.close().await;
        let reopened = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(temp.path().join("fixture.sqlite")),
            )
            .await
            .unwrap();
        let durable = RepositoryMemoryStore::with_artifacts(
            &reopened,
            repo,
            files::RepositoryMemoryStore::paths_for_repository(repo),
        );
        assert_eq!(
            durable.state().await.unwrap().status,
            RepositoryWikiStatus::Current
        );
        assert_eq!(
            durable
                .receipt(event.event_id)
                .await
                .unwrap()
                .unwrap()
                .result,
            ReconciliationResult::NoOp
        );
        assert_eq!(
            durable
                .publication(publication.run_id)
                .await
                .unwrap()
                .unwrap()
                .maintenance_commit,
            publication.maintenance_commit
        );
        reopened.close().await;
    }
}
