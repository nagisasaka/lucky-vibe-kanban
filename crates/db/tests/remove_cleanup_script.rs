use std::{borrow::Cow, path::Path};

use db::models::{
    execution_process::{
        ExecutionProcess, ExecutionProcessRunReason, ExecutionProcessView, ExecutorActionField,
    },
    execution_process_repo_state::ExecutionProcessRepoState,
    repo::{Repo, UpdateRepo},
    workspace::Workspace,
};
use serde_json::json;
use sqlite_test_init as _;
use sqlx::{SqlitePool, migrate::Migrator, sqlite::SqlitePoolOptions};
use utils::execution_logs::{process_log_file_path_in_root, read_execution_log_file};
use uuid::Uuid;

async fn assert_setting_removed(pool: &SqlitePool) -> anyhow::Result<()> {
    assert!(
        sqlx::query("SELECT name FROM pragma_table_info('repos') WHERE name='cleanup_script'")
            .fetch_optional(pool)
            .await?
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn fresh_database_supports_only_current_repository_settings() -> anyhow::Result<()> {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await?;
    db::run_migrations(&pool).await?;
    assert_setting_removed(&pool).await?;
    let repo = Repo::find_or_create(&pool, Path::new("example"), "Example").await?;
    assert!(serde_json::from_value::<UpdateRepo>(json!({"cleanup_script": "retired"})).is_err());
    let patch = serde_json::from_value(json!({
        "setup_script": "setup",
        "archive_script": "archive",
        "parallel_setup_script": true,
        "copy_files": ".env",
        "dev_server_script": "serve",
        "default_working_dir": "subdir",
        "default_target_branch": "main"
    }))?;
    let saved = Repo::update(&pool, repo.id, &patch).await?;
    let settings = serde_json::to_value(saved)?;
    assert!(settings.get("cleanup_script").is_none());
    for (key, value) in serde_json::to_value(patch)?.as_object().unwrap() {
        assert_eq!(settings[key], *value, "{key}");
    }
    Ok(())
}

#[tokio::test]
async fn upgrade_preserves_script_history_commit_references_and_logs() -> anyhow::Result<()> {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await?;
    let all = sqlx::migrate!("./migrations");
    Migrator {
        migrations: Cow::Owned(
            all.iter()
                .filter(|m| m.version < 20261224125806)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
    .run(&pool)
    .await?;

    let workspace = Uuid::new_v4();
    let session = Uuid::new_v4();
    let process = Uuid::new_v4();
    let repo = Uuid::new_v4();
    sqlx::query("INSERT INTO repos(id, path, name, display_name, setup_script, cleanup_script, archive_script, dev_server_script) VALUES (?, 'example', 'example', 'Example', 'setup', 'retired', 'archive', 'serve')")
        .bind(repo).execute(&pool).await?;
    sqlx::query("INSERT INTO workspaces(id, branch) VALUES (?, 'fixture')")
        .bind(workspace)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO sessions(id, workspace_id) VALUES (?, ?)")
        .bind(session)
        .bind(workspace)
        .execute(&pool)
        .await?;
    let action = json!({
        "typ": {"type":"ScriptRequest", "script":"retired", "language":"Bash", "context":"CleanupScript", "working_dir":"example"},
        "next_action": {
            "typ": {"type":"ScriptRequest", "script":"other", "language":"Bash", "context":"CleanupScript", "working_dir":"second"},
            "next_action": null
        }
    });
    sqlx::query("INSERT INTO execution_processes(id, session_id, run_reason, executor_action, status, exit_code, completed_at) VALUES (?, ?, 'cleanupscript', ?, 'failed', 1, datetime('now','subsec'))")
        .bind(process).bind(session).bind(action.to_string()).execute(&pool).await?;
    sqlx::query("INSERT INTO execution_process_repo_states(id, execution_process_id, repo_id, before_head_commit, after_head_commit) VALUES (?, ?, ?, 'before', 'after')")
        .bind(Uuid::new_v4()).bind(process).bind(repo).execute(&pool).await?;
    let root = tempfile::tempdir()?;
    let path = process_log_file_path_in_root(root.path(), session, process);
    let log = "{\"Stderr\":\"old failure\"}\n";
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(path, log)?;

    db::run_migrations(&pool).await?;
    assert_setting_removed(&pool).await?;
    let saved = Repo::find_by_id(&pool, repo).await?.unwrap();
    assert_eq!(saved.setup_script.as_deref(), Some("setup"));
    assert_eq!(saved.archive_script.as_deref(), Some("archive"));
    assert_eq!(saved.dev_server_script.as_deref(), Some("serve"));

    let mut history = ExecutionProcess::find_by_session_id(&pool, session, false).await?;
    assert_eq!(history.len(), 1);
    let record = history.pop().unwrap();
    assert!(record.executor_action().is_err());
    let view = ExecutionProcessView::from(record);
    assert_eq!(view.run_reason, ExecutionProcessRunReason::CleanupScript);
    assert!(matches!(
        &view.executor_action.0,
        ExecutorActionField::Other(_)
    ));
    let serialized = serde_json::to_value(&view)?;
    assert_eq!(serialized["executor_action"], action);
    assert_eq!(serialized["run_reason"], "cleanupscript");
    assert_eq!(serialized["status"], "failed");
    let path = process_log_file_path_in_root(root.path(), view.session_id, view.id);
    assert_eq!(read_execution_log_file(&path).await?, log);
    let states = ExecutionProcessRepoState::find_by_execution_process_id(&pool, view.id).await?;
    assert_eq!(states[0].repo_id, repo);
    assert_eq!(states[0].before_head_commit.as_deref(), Some("before"));
    assert_eq!(states[0].after_head_commit.as_deref(), Some("after"));

    // The historical failure is visible in the session, but no longer drives current status.
    let current = Workspace::find_by_id_with_status(&pool, workspace)
        .await?
        .unwrap();
    assert!(!current.is_errored && !current.is_running);
    Ok(())
}
