use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqliteConnection, SqlitePool};
use thiserror::Error;
use ts_rs::TS;
use uuid::Uuid;

#[cfg(test)]
use super::workspace::Workspace;

#[derive(Debug, Error)]
pub enum SessionError {
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error("Session not found")]
    NotFound,
    #[error("Workspace not found")]
    WorkspaceNotFound,
    #[error("Executor mismatch: session uses {expected} but request specified {actual}")]
    ExecutorMismatch { expected: String, actual: String },
}

#[derive(Debug, Clone, FromRow, Serialize, Deserialize, TS)]
pub struct Session {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub name: Option<String>,
    pub executor: Option<String>,
    pub agent_working_dir: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize, TS)]
pub struct CreateSession {
    pub executor: Option<String>,
    pub name: Option<String>,
}

impl Session {
    pub async fn find_by_id(pool: &SqlitePool, id: Uuid) -> Result<Option<Self>, sqlx::Error> {
        sqlx::query_as!(
            Session,
            r#"SELECT id AS "id!: Uuid",
                      workspace_id AS "workspace_id!: Uuid",
                      name,
                      executor,
                      agent_working_dir,
                      created_at AS "created_at!: DateTime<Utc>",
                      updated_at AS "updated_at!: DateTime<Utc>"
               FROM sessions
               WHERE id = $1"#,
            id
        )
        .fetch_optional(pool)
        .await
    }

    /// Find all sessions for a workspace, ordered by most recently used.
    /// "Most recently used" includes canonical AgentRuns and legacy non-dev scripts.
    /// Sessions with no executions fall back to created_at for ordering.
    /// Equal last-used timestamps have no specified relative order.
    pub async fn find_by_workspace_id<'e>(
        executor: impl sqlx::SqliteExecutor<'e>,
        workspace_id: Uuid,
    ) -> Result<Vec<Self>, sqlx::Error> {
        sqlx::query_as!(
            Session,
            r#"SELECT s.id AS "id!: Uuid",
                      s.workspace_id AS "workspace_id!: Uuid",
                      s.name,
                      s.executor,
                      s.agent_working_dir,
                      s.created_at AS "created_at!: DateTime<Utc>",
                      s.updated_at AS "updated_at!: DateTime<Utc>"
               FROM sessions s
               WHERE s.workspace_id = $1
               ORDER BY COALESCE((
                   SELECT MAX(activity.created_at)
                   FROM (
                       SELECT created_at FROM execution_processes
                       WHERE session_id = s.id
                         AND run_reason != 'devserver' AND dropped = FALSE
                       UNION ALL
                       SELECT created_at FROM agent_runs WHERE session_id = s.id
                   ) activity
               ), s.created_at) DESC"#,
            workspace_id
        )
        .fetch_all(executor)
        .await
    }

    /// Find the most recently used session for a workspace.
    /// "Most recently used" includes canonical AgentRuns and legacy non-dev scripts.
    /// Sessions with no executions fall back to created_at for ordering.
    /// Equal last-used timestamps have no specified relative order.
    pub async fn find_latest_by_workspace_id(
        pool: &SqlitePool,
        workspace_id: Uuid,
    ) -> Result<Option<Self>, sqlx::Error> {
        sqlx::query_as!(
            Session,
            r#"SELECT s.id AS "id!: Uuid",
                      s.workspace_id AS "workspace_id!: Uuid",
                      s.name,
                      s.executor,
                      s.agent_working_dir,
                      s.created_at AS "created_at!: DateTime<Utc>",
                      s.updated_at AS "updated_at!: DateTime<Utc>"
               FROM sessions s
               WHERE s.workspace_id = $1
               ORDER BY COALESCE((
                   SELECT MAX(activity.created_at)
                   FROM (
                       SELECT created_at FROM execution_processes
                       WHERE session_id = s.id
                         AND run_reason != 'devserver' AND dropped = FALSE
                       UNION ALL
                       SELECT created_at FROM agent_runs WHERE session_id = s.id
                   ) activity
               ), s.created_at) DESC
               LIMIT 1"#,
            workspace_id
        )
        .fetch_optional(pool)
        .await
    }

    pub async fn create(
        pool: &SqlitePool,
        data: &CreateSession,
        id: Uuid,
        workspace_id: Uuid,
    ) -> Result<Self, SessionError> {
        let agent_working_dir = Self::resolve_agent_working_dir(pool, workspace_id).await?;
        let mut tx = pool.begin().await?;
        let session =
            Self::create_with_working_dir(&mut tx, data, id, workspace_id, agent_working_dir)
                .await?;
        let events = crate::domain_events::for_workspace(
            pool,
            &mut tx,
            workspace_id,
            crate::domain_events::Detail::SessionCreated {
                workspace_id,
                session_id: id,
            },
        )
        .await;
        crate::ui_changes::commit(
            tx,
            pool,
            crate::ui_changes::UiChange::WorkspaceSessions(workspace_id),
        )
        .await?;
        crate::domain_events::publish(pool, events).await;
        Ok(session)
    }

    /// Insert into the caller's transaction using the same Session creation
    /// rules. Resource preparation resolves the working directory before taking
    /// the write lock; it does not create a Session outside the graph commit.
    pub async fn create_with_working_dir(
        connection: &mut SqliteConnection,
        data: &CreateSession,
        id: Uuid,
        workspace_id: Uuid,
        agent_working_dir: Option<String>,
    ) -> Result<Self, SessionError> {
        let name = data.name.as_deref().filter(|s| !s.is_empty());

        Ok(sqlx::query_as!(
            Session,
            r#"INSERT INTO sessions (id, workspace_id, name, executor, agent_working_dir)
               VALUES ($1, $2, $3, $4, $5)
               RETURNING id AS "id!: Uuid",
                         workspace_id AS "workspace_id!: Uuid",
                         name,
                         executor,
                         agent_working_dir,
                         created_at AS "created_at!: DateTime<Utc>",
                         updated_at AS "updated_at!: DateTime<Utc>""#,
            id,
            workspace_id,
            name,
            data.executor,
            agent_working_dir
        )
        // Drain SQLite RETURNING through SQLITE_DONE before the caller commits.
        .fetch_all(connection)
        .await?
        .into_iter()
        .next()
        .ok_or(sqlx::Error::RowNotFound)?)
    }

    pub async fn resolve_agent_working_dir(
        pool: &SqlitePool,
        workspace_id: Uuid,
    ) -> Result<Option<String>, sqlx::Error> {
        // New sessions always use the Workspace root (common root for Git,
        // selected directory for direct folders). Keep existing saved paths intact.
        let _ = (pool, workspace_id);
        Ok(None)
    }

    pub async fn update(
        pool: &SqlitePool,
        session: &Self,
        name: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        let mut tx = pool.begin().await?;
        let name_value = name.filter(|s| !s.is_empty());
        let name_provided = name.is_some();

        let result = sqlx::query!(
            r#"UPDATE sessions SET
                name = CASE WHEN $1 THEN $2 ELSE name END,
                updated_at = datetime('now', 'subsec')
            WHERE id = $3"#,
            name_provided,
            name_value,
            session.id
        )
        .execute(&mut *tx)
        .await?;
        crate::ui_changes::commit_many(
            tx,
            pool,
            (result.rows_affected() != 0).then_some(
                crate::ui_changes::UiChange::WorkspaceSessions(session.workspace_id),
            ),
        )
        .await
    }

    pub async fn update_executor(
        pool: &SqlitePool,
        session: &Self,
        executor: &str,
    ) -> Result<(), sqlx::Error> {
        let mut tx = pool.begin().await?;
        let result = sqlx::query!(
            r#"UPDATE sessions SET executor = $1, updated_at = CURRENT_TIMESTAMP WHERE id = $2"#,
            executor,
            session.id
        )
        .execute(&mut *tx)
        .await?;
        crate::ui_changes::commit_many(
            tx,
            pool,
            (result.rows_affected() != 0).then_some(
                crate::ui_changes::UiChange::WorkspaceSessions(session.workspace_id),
            ),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn nullable_legacy_activity_uses_non_null_max_or_session_creation() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        // Current history timestamps are NOT NULL. Model an older nullable history
        // independently to guard MAX/COALESCE semantics without weakening the schema.
        sqlx::raw_sql(
            "CREATE TABLE sessions (id BLOB, workspace_id BLOB, name TEXT, executor TEXT,
             agent_working_dir TEXT, created_at TEXT, updated_at TEXT);
             CREATE TABLE execution_processes(session_id BLOB,created_at TEXT,run_reason TEXT,dropped INTEGER);
             CREATE TABLE agent_runs(session_id BLOB,created_at TEXT);",
        ).execute(&pool).await.unwrap();
        let workspace = Uuid::new_v4();
        let ids = [Uuid::new_v4(), Uuid::new_v4()];
        for (id, created) in [
            (ids[0], "2026-09-01 00:00:00"),
            (ids[1], "2026-09-02 00:00:00"),
        ] {
            sqlx::query(
                "INSERT INTO sessions(id,workspace_id,created_at,updated_at) VALUES(?,?,?,?)",
            )
            .bind(id)
            .bind(workspace)
            .bind(created)
            .bind(created)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query("INSERT INTO execution_processes VALUES(?,NULL,'setupscript',0)")
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("INSERT INTO agent_runs VALUES(?,NULL)")
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
        }
        assert_eq!(
            Session::find_latest_by_workspace_id(&pool, workspace)
                .await
                .unwrap()
                .unwrap()
                .id,
            ids[1]
        );
        sqlx::query(
            "INSERT INTO execution_processes VALUES(?,'2026-09-03 00:00:00','cleanupscript',0)",
        )
        .bind(ids[0])
        .execute(&pool)
        .await
        .unwrap();
        let sessions = Session::find_by_workspace_id(&pool, workspace)
            .await
            .unwrap();
        assert_eq!(sessions.iter().map(|s| s.id).collect::<Vec<_>>(), ids);
        assert_eq!(
            Session::find_latest_by_workspace_id(&pool, workspace)
                .await
                .unwrap()
                .unwrap()
                .id,
            ids[0]
        );
    }

    #[tokio::test]
    async fn workspace_activity_order_preserves_filters_fallback_and_ties() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let mut workspaces = Vec::new();
        for _ in 0..3 {
            workspaces.push(
                Workspace::create(
                    &pool,
                    &super::super::workspace::CreateWorkspace {
                        name: None,
                        branch: "activity-fixture".into(),
                    },
                    Uuid::new_v4(),
                )
                .await
                .unwrap(),
            );
        }
        // Workspace scoping also isolates sessions belonging to different Projects.
        for (index, workspace) in workspaces[..2].iter().enumerate() {
            let project = Uuid::new_v4();
            let status = Uuid::new_v4();
            let issue = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'activity-fixture',?)")
                .bind(project)
                .bind(format!("FIX{index}"))
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order) VALUES(?,?,'Todo','blue',0)")
                .bind(status).bind(project).execute(&pool).await.unwrap();
            sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) VALUES(?,?,1,'TEST-1',?,'fixture',0)")
                .bind(issue).bind(project).bind(status).execute(&pool).await.unwrap();
            sqlx::query(
                "INSERT INTO local_workspace_links(workspace_id,project_id,issue_id) VALUES(?,?,?)",
            )
            .bind(workspace.id)
            .bind(project)
            .bind(issue)
            .execute(&pool)
            .await
            .unwrap();
        }
        let mut sessions = Vec::new();
        // Four sessions in one workspace, one in another, and an empty workspace.
        for (i, created) in [
            "2026-09-01 00:00:01",
            "2026-09-01 00:00:02",
            "2026-09-01 00:00:03",
            "2026-09-01 00:00:02",
            "2026-09-01 00:00:05",
        ]
        .iter()
        .enumerate()
        {
            let session = Session::create(
                &pool,
                &CreateSession {
                    name: None,
                    executor: None,
                },
                Uuid::new_v4(),
                workspaces[usize::from(i == 4)].id,
            )
            .await
            .unwrap();
            sqlx::query("UPDATE sessions SET created_at=? WHERE id=?")
                .bind(created)
                .bind(session.id)
                .execute(&pool)
                .await
                .unwrap();
            sessions.push(session);
        }
        // Legacy timestamps, both live script kinds, and newer excluded activity.
        for (session, reason, dropped, created) in [
            (0, "setupscript", false, "2026-09-02 00:00:00"),
            (1, "cleanupscript", false, "2026-09-02 00:00:00"),
            (2, "devserver", false, "2026-09-09 00:00:00"),
            (3, "setupscript", true, "2026-09-09 00:00:00"),
            (4, "archivescript", false, "2026-09-10 00:00:00"),
        ] {
            sqlx::query("INSERT INTO execution_processes (id,session_id,run_reason,dropped,created_at) VALUES (?,?,?,?,?)")
                .bind(Uuid::new_v4()).bind(sessions[session].id).bind(reason)
                .bind(dropped).bind(created).execute(&pool).await.unwrap();
        }
        // Canonical-only and mixed history. An older run must not hide a newer script.
        for (session, created) in [
            (0, "2026-09-01 00:00:00"),
            (1, "2026-09-02 00:00:00"),
            (2, "2026-09-01 00:00:01"),
            (4, "2026-09-11 00:00:00"),
        ] {
            let run = Uuid::new_v4();
            sqlx::query("INSERT INTO agent_runs (id,session_id,workspace_id,request_id,idempotency_key,correlation_id,schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,request_envelope,created_at) VALUES (?,?,?,?,?,?,1,1,'codex:default','codex','isolated_worktree','/fixture','{}',?)")
                .bind(run).bind(sessions[session].id).bind(sessions[session].workspace_id)
                .bind(Uuid::new_v4()).bind(run.to_string()).bind(run).bind(created)
                .execute(&pool).await.unwrap();
        }
        for workspace in &workspaces {
            // The previous whole-database aggregate is the semantic reference.
            let expected: Vec<(Uuid, String)> = sqlx::query_as(
                "SELECT s.id, COALESCE(a.last_used,s.created_at) FROM sessions s
                 LEFT JOIN (
                    SELECT session_id, MAX(created_at) AS last_used FROM (
                        SELECT session_id,created_at FROM execution_processes
                        WHERE run_reason != 'devserver' AND dropped = FALSE
                        UNION ALL SELECT session_id,created_at FROM agent_runs
                    ) GROUP BY session_id
                 ) a ON a.session_id=s.id WHERE s.workspace_id=?
                 ORDER BY COALESCE(a.last_used,s.created_at) DESC",
            )
            .bind(workspace.id)
            .fetch_all(&pool)
            .await
            .unwrap();
            let actual = Session::find_by_workspace_id(&pool, workspace.id)
                .await
                .unwrap();
            assert_eq!(actual.len(), expected.len());
            let mut actual_ids: Vec<_> = actual.iter().map(|s| s.id).collect();
            let mut expected_ids: Vec<_> = expected.iter().map(|(id, _)| *id).collect();
            actual_ids.sort();
            expected_ids.sort();
            assert_eq!(actual_ids, expected_ids);
            // Compare timestamps, allowing the existing unspecified order within ties.
            let actual_times: Vec<_> = actual
                .iter()
                .map(|s| &expected.iter().find(|(id, _)| *id == s.id).unwrap().1)
                .collect();
            let expected_times: Vec<_> = expected.iter().map(|(_, time)| time).collect();
            assert_eq!(actual_times, expected_times);
            let latest = Session::find_latest_by_workspace_id(&pool, workspace.id)
                .await
                .unwrap();
            if let Some(latest) = latest {
                assert_eq!(
                    expected.iter().find(|(id, _)| *id == latest.id).unwrap().1,
                    expected[0].1
                );
            } else {
                assert!(expected.is_empty());
            }
        }
        let actual = Session::find_by_workspace_id(&pool, workspaces[0].id)
            .await
            .unwrap();
        assert!(
            actual[..2]
                .iter()
                .all(|s| [sessions[0].id, sessions[1].id].contains(&s.id))
        );
        // A non-null history timestamp wins even when older than Session.created_at.
        assert_eq!(actual[2].id, sessions[3].id);
        assert_eq!(actual[3].id, sessions[2].id);
        assert!(
            actual
                .iter()
                .all(|s| s.name.is_none() && s.executor.is_none() && s.agent_working_dir.is_none())
        );
    }

    #[tokio::test]
    async fn latest_session_includes_canonical_activity_without_creating_any_session() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let ws = Workspace::create(
            &pool,
            &super::super::workspace::CreateWorkspace {
                name: None,
                branch: "fixture".into(),
            },
            Uuid::new_v4(),
        )
        .await
        .unwrap();
        let mut sessions = Vec::new();
        for (name, created) in [
            ("generate", "2026-09-01T00:00:00Z"),
            ("review", "2026-09-01T00:00:01Z"),
            ("refine", "2026-09-01T00:00:02Z"),
        ] {
            let session = Session::create(
                &pool,
                &CreateSession {
                    name: Some(name.into()),
                    executor: None,
                },
                Uuid::new_v4(),
                ws.id,
            )
            .await
            .unwrap();
            sqlx::query("UPDATE sessions SET created_at=? WHERE id=?")
                .bind(created)
                .bind(session.id)
                .execute(&pool)
                .await
                .unwrap();
            sessions.push(session);
        }
        assert_eq!(
            Session::find_latest_by_workspace_id(&pool, ws.id)
                .await
                .unwrap()
                .unwrap()
                .id,
            sessions[2].id
        );
        let run = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_runs (id,session_id,workspace_id,request_id,idempotency_key,correlation_id,schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,request_envelope,created_at) VALUES (?,?,?,?,?,?,1,1,'codex:default','codex','isolated_worktree','/fixture','{}','2026-09-01T00:01:00Z')")
            .bind(run).bind(sessions[0].id).bind(ws.id).bind(Uuid::new_v4())
            .bind(run.to_string()).bind(run).execute(&pool).await.unwrap();
        assert_eq!(
            Session::find_by_workspace_id(&pool, ws.id).await.unwrap()[0].id,
            sessions[0].id
        );
        assert_eq!(
            Session::find_latest_by_workspace_id(&pool, ws.id)
                .await
                .unwrap()
                .unwrap()
                .id,
            sessions[0].id
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sessions")
                .fetch_one(&pool)
                .await
                .unwrap(),
            3
        );
    }
}
