//! Permanent deletion uses the standalone HTTP Workspace deletion services.
use std::{
    collections::HashMap,
    sync::LazyLock,
    time::{Duration, Instant},
};

use anyhow::ensure;
use db::models::workspace::Workspace;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use utils::mcp_error::{Category, Outcome};
use uuid::Uuid;
use workspace_manager::WorkspaceDeletionContext;

use super::{
    Remote, errors,
    read::{arguments, definition},
};
use crate::routes::workspaces::core::{
    ARCHIVE_REQUIRED, ConfirmedWorkspaceDeletion, MANAGED_FILES_WARNING, WorkspaceDeleteError,
    branch_targets, check_workspace_deletion, check_workspace_deletion_path_overlap,
    delete_workspace_and_start_cleanup, validate_workspace_deletion_path,
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Prepare {
    workspace_id: Uuid,
    /// Include the listed local Git branches in the deletion.
    #[serde(default)]
    delete_branches: bool,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Confirm {
    confirmation_token: Uuid,
    request_id: Uuid,
}

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    vec![
        definition::<Prepare>(
            "prepare_workspace_delete",
            "Preview permanent Workspace deletion and obtain a confirmation token. Archive an active remote Workspace first. Optionally include its local Git branches. This operation does not delete anything.",
        ),
        definition::<Confirm>(
            "confirm_workspace_delete",
            "Permanently delete the confirmed Workspace using its confirmation token, including its records, execution history, owned attachment originals and LVK-managed working directory. Delete or retain local Git branches according to the confirmed selection. Preserve Project shared storage.",
        ),
    ]
}

struct Prepared {
    owner: String,
    target: ConfirmedWorkspaceDeletion,
    expires: Instant,
}
static PREPARED: LazyLock<Mutex<HashMap<Uuid, Prepared>>> = LazyLock::new(Mutex::default);

pub(super) async fn call(
    remote: &Remote,
    owner: String,
    name: &str,
    input: Value,
) -> anyhow::Result<Value> {
    if name == "prepare_workspace_delete" {
        let a: Prepare = arguments(input)?;
        let mut tx = remote.pool.begin().await?;
        let membership = remote
            .workspace_membership_on(&mut tx, a.workspace_id)
            .await?;
        let ws = Workspace::find_by_id(&mut *tx, a.workspace_id)
            .await?
            .ok_or_else(|| errors::rejection(Category::NotFound))?;
        check_workspace_deletion(&mut tx, &ws)
            .await
            .map_err(|error| match error {
                crate::error::ApiError::Conflict(ref message) if message == ARCHIVE_REQUIRED => {
                    errors::rejection_with_message(Category::Conflict, ARCHIVE_REQUIRED)
                }
                other => other.into(),
            })?;
        let mut context = WorkspaceDeletionContext::load(&mut tx, &ws).await?;
        validate_workspace_deletion_path(&ws, &mut context)?;
        check_workspace_deletion_path_overlap(&mut tx, &context).await?;
        let branches = a.delete_branches.then(|| branch_targets(&context));
        let (runs, attachments): (i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM agent_runs WHERE workspace_id=?1),
                    (SELECT COUNT(*) FROM attachments WHERE workspace_id=?1 AND deleted_at IS NULL)"
        ).bind(ws.id).fetch_one(&mut *tx).await?;
        tx.rollback().await?;
        let token = Uuid::new_v4();
        let result = json!({
            "workspace_id":ws.id,"name":ws.name,"branch":ws.branch,"managed_path":context.workspace_dir,
            "session_count":context.session_ids.len(),"run_count":runs,"attachment_count":attachments,
            "confirmation_token":token,"expires_at":chrono::Utc::now()+chrono::Duration::minutes(10),
            "delete_branches":a.delete_branches,"branches":branches.as_deref().unwrap_or_default(),
            "managed_files_warning":context.workspace_dir.is_some().then_some(MANAGED_FILES_WARNING),
            "message":if a.delete_branches {"Confirm permanent removal of the Workspace, its history, all finalized Change Manifests across all Runs and Repositories of this Workspace, and the listed local branches. External folders are kept."} else {"Confirm permanent removal of this Workspace, its history and all its finalized Change Manifests across all Runs and Repositories. Keep Git branches and external folders."}
        });
        let mut tokens = PREPARED.lock().await;
        tokens.retain(|_, p| p.expires > Instant::now());
        tokens.insert(
            token,
            Prepared {
                owner,
                target: ConfirmedWorkspaceDeletion {
                    workspace_id: ws.id,
                    membership,
                    managed_path: context.workspace_dir,
                    branches,
                },
                expires: Instant::now() + Duration::from_secs(600),
            },
        );
        return Ok(result);
    }

    let a: Confirm = arguments(input.clone())?;
    let store = remote.operations();
    if let Some(receipt) = store.replay(&owner, a.request_id, name, &input).await? {
        if let Some(project) = receipt.project_id {
            remote.require_project(project).await?;
        }
        return Ok(remote.receipt_value(receipt));
    }
    let (project, targets) = PREPARED
        .lock()
        .await
        .get(&a.confirmation_token)
        .filter(|p| p.owner == owner && p.expires > Instant::now())
        .map(|p| {
            let mut targets = json!({"workspace_id":p.target.workspace_id});
            if let Some(branches) = &p.target.branches {
                targets["branches"] = json!(branches);
            }
            (p.target.membership.0, targets)
        })
        .ok_or_else(|| {
            errors::rejection_with_message(
                Category::Conflict,
                "Confirmation unavailable; check get_operation before preparing again",
            )
        })?;
    let owned = remote.clone();
    let token = a.confirmation_token;
    let execute = {
        let owner = owner.clone();
        move |_| async move {
            match execute_delete(&owned, &owner, token).await {
                Ok(result) if result["outcome"] == "partial" => ("failed", result),
                Ok(result) => ("succeeded", result),
                Err(error) => {
                    let diagnostic = errors::diagnostic(&error, false);
                    let status = if diagnostic.outcome == Outcome::Unknown {
                        "uncertain"
                    } else {
                        "failed"
                    };
                    (status, json!({"error":diagnostic}))
                }
            }
        }
    };
    let receipt = store
        .submit_and_wait(
            owner,
            a.request_id,
            project,
            name.into(),
            input,
            targets,
            execute,
        )
        .await?;
    Ok(remote.receipt_value(receipt))
}

async fn execute_delete(remote: &Remote, owner: &str, token: Uuid) -> anyhow::Result<Value> {
    let deployment = remote
        .runtime
        .as_ref()
        .and_then(|runtime| runtime.deployment())
        .ok_or_else(|| errors::rejection(Category::Unavailable))?;
    let prepared = PREPARED
        .lock()
        .await
        .remove(&token)
        .ok_or_else(|| errors::rejection(Category::Conflict))?;
    ensure!(
        prepared.owner == owner,
        errors::rejection(Category::Conflict)
    );
    let target = &prepared.target;
    let id = target.workspace_id;
    let deletion = {
        // HTTP obtains the same lock in its Workspace mutation middleware.
        let _admission = services::services::integration_admission::MUTATIONS
            .lock()
            .await;
        ensure!(
            prepared.expires > Instant::now(),
            errors::rejection(Category::Conflict)
        );
        delete_workspace_and_start_cleanup(
            deployment,
            id,
            target.branches.is_some(),
            Some((target, &remote.config.project_ids)),
        )
        .await
        .map_err(|error| match error {
            WorkspaceDeleteError::Rejected(error) => anyhow::Error::from(error),
            WorkspaceDeleteError::Commit(error) if db::commit_definitely_rejected(&error) => {
                error.into()
            }
            WorkspaceDeleteError::Commit(_) => errors::unknown(),
        })?
    };
    let (cleanup, branches) = deletion.cleanup.await.map_err(|_| errors::unknown())?;
    let partial = cleanup.worktree_error.is_some()
        || !cleanup.session_errors.is_empty()
        || !deletion.originals_removed
        || branches.iter().any(|branch| branch.status == "failed");
    Ok(json!({
        "workspace_id":id,"database_deleted":true,
        "outcome":if partial { "partial" } else { "completed" },
        "worktree_cleanup":if cleanup.worktree_error.is_none() { "completed" } else { "failed" },
        "session_cleanup":if cleanup.session_errors.is_empty() { "completed" } else { "failed" },
        "cleanup_errors":cleanup.session_errors.into_iter().chain(cleanup.worktree_error).collect::<Vec<_>>(),
        "branches":branches,
        "original_cleanup":if deletion.originals_removed { "completed" } else { "pending_retry" }
    }))
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, sync::Arc};

    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use db::models::{
        repo::Repo,
        workspace::CreateWorkspace,
        workspace_repo::{CreateWorkspaceRepo, WorkspaceRepo},
    };
    use deployment::Deployment;
    use tower::ServiceExt;

    use super::*;
    use crate::DeploymentImpl;

    #[tokio::test]
    async fn workspace_mcp_deletion_matches_http_branch_selection() -> anyhow::Result<()> {
        if !crate::routes::workspaces::archive::tests::in_retry_test_instance() {
            return Ok(());
        }
        let instance = PathBuf::from(std::env::var("LVK_INSTANCE_DIR")?);
        ensure!(instance.is_absolute() && !instance.join("data/db.v2.sqlite").exists());
        let shutdown = tokio_util::sync::CancellationToken::new();
        let deployment = DeploymentImpl::new(shutdown.clone()).await?;
        let result = compare_branch_selection(&deployment, &instance).await;
        shutdown.cancel();
        result
    }

    async fn compare_branch_selection(
        deployment: &DeploymentImpl,
        instance: &std::path::Path,
    ) -> anyhow::Result<()> {
        let pool = &deployment.db().pool;
        let source = instance.join("workspace-delete-repo");
        std::fs::create_dir(&source)?;
        let cli = git::GitCli::new();
        cli.git(&source, ["init", "-b", "main"])?;
        cli.git(
            &source,
            [
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "--allow-empty",
                "-m",
                "initial",
            ],
        )?;
        let repo = Repo::find_or_create(pool, &source, "fixture").await?;
        let project = Uuid::new_v4();
        let issue = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'Deletion fixture','DEL')")
            .bind(project)
            .execute(pool)
            .await?;
        let status =
            crate::routes::local_remote::ensure_default_statuses(pool, project).await?[0].id;
        sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) VALUES(?,?,1,'DEL-1',?,'Deletion fixture',0)")
            .bind(issue).bind(project).bind(status).execute(pool).await?;
        let mut config = super::super::tests::config();
        config.project_ids.insert(project);
        let remote = Remote {
            hosts: None,
            environment: None,
            launch: None,
            runtime: Some(Arc::new(super::super::runtime_write::ExistingRuntime(
                deployment.clone(),
            ))),
            process_instance: Uuid::new_v4(),
            pool: pool.clone(),
            config: Arc::new(config),
        };
        let prepare = async |workspace: Uuid, delete_branches: bool| {
            call(
                &remote,
                "workspace-delete-fixture".into(),
                "prepare_workspace_delete",
                json!({"workspace_id":workspace,"delete_branches":delete_branches}),
            )
            .await
        };
        let confirm = async |input: Value| {
            call(
                &remote,
                "workspace-delete-fixture".into(),
                "confirm_workspace_delete",
                input,
            )
            .await
        };

        let base = worktree_manager::WorktreeManager::get_worktree_base_dir();
        std::fs::create_dir_all(&base)?;
        for (delete_branches, open_pr) in [(false, false), (true, false), (true, true)] {
            for mcp in [false, true] {
                let branch = format!("test-{mcp}-{delete_branches}-{open_pr}");
                let (workspace, dir) = create_checkout(pool, &repo, &base, &branch).await?;
                let event = Uuid::new_v4();
                crate::change_manifests::tests::publish_fixture(
                    pool, repo.id, workspace, issue, event,
                )
                .await;
                let detail = || {
                    crate::routes::repo::get_change_manifest(
                        axum::extract::State(deployment.clone()),
                        axum::extract::Path((repo.id, event)),
                    )
                };
                assert_eq!(detail().await?.0, StatusCode::OK);
                if !delete_branches {
                    cli.git(&repo.worktree_dir(&dir), ["checkout", "--detach"])?;
                }

                if mcp {
                    let preview = prepare(workspace, delete_branches).await?;
                    assert!(
                        preview["message"]
                            .as_str()
                            .unwrap()
                            .contains("finalized Change Manifests")
                    );
                    assert_eq!(
                        preview["branches"].as_array().unwrap().len(),
                        usize::from(delete_branches)
                    );
                    if !delete_branches {
                        create_running_dev_server(pool, workspace).await?;
                    }
                    let request = confirmation(&preview);
                    if open_pr {
                        create_open_pr(pool, workspace).await?;
                    }
                    let receipt = confirm(request.clone()).await?;
                    assert_eq!(receipt["status"], "succeeded", "{receipt}");
                    assert_eq!(receipt["result"]["worktree_cleanup"], "completed");
                    if delete_branches {
                        assert_eq!(preview["branches"][0]["workspace_id"], json!(workspace));
                        assert_eq!(
                            receipt["result"]["branches"][0]["repository_id"],
                            json!(repo.id)
                        );
                        assert_eq!(
                            receipt["result"]["branches"][0]["status"],
                            if open_pr { "retained" } else { "deleted" }
                        );
                    }
                    assert_eq!(confirm(request).await?, receipt);
                } else {
                    if open_pr {
                        create_open_pr(pool, workspace).await?;
                    }
                    assert_eq!(
                        http_delete(deployment, workspace, delete_branches).await?,
                        StatusCode::ACCEPTED
                    );
                }

                assert!(Workspace::find_by_id(pool, workspace).await?.is_none());
                assert_eq!(detail().await?.0, StatusCode::NOT_FOUND);
                let branch_exists = || deployment.git().get_branch_oid(&source, &branch).is_ok();
                tokio::time::timeout(Duration::from_secs(5), async {
                    while dir.exists() || (delete_branches && !open_pr && branch_exists()) {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                })
                .await?;
                assert_eq!(branch_exists(), !delete_branches || open_pr);
            }
        }
        // Neither API needs a Worker or a Main checkout to discard a revoked
        // assignment. Active assignments must first be archived.
        for mcp in [false, true] {
            let id = Uuid::new_v4();
            let branch = format!("remote-{mcp}");
            Workspace::create(
                pool,
                &CreateWorkspace {
                    branch: branch.clone(),
                    name: None,
                },
                id,
            )
            .await?;
            WorkspaceRepo::create_many(
                pool,
                id,
                &[CreateWorkspaceRepo {
                    repo_id: repo.id,
                    target_branch: "main".into(),
                }],
            )
            .await?;
            cli.git(&source, ["branch", &branch])?;
            let a = db::models::workspace_assignment::Assignment::assign(
                pool,
                id,
                Uuid::new_v4(),
                Uuid::new_v4(),
            )
            .await?;
            a.synced(pool).await?;
            let store = services::services::remote_workspace::store_path(&a);
            let stores = store.parent().unwrap();
            std::fs::create_dir_all(&store)?;
            std::fs::create_dir(stores.join("0"))?;
            if mcp {
                assert_eq!(
                    errors::message(&prepare(id, true).await.unwrap_err()),
                    ARCHIVE_REQUIRED
                );
            } else {
                assert_eq!(
                    http_delete(deployment, id, false).await?,
                    StatusCode::CONFLICT
                );
            }
            assert!(store.exists());
            a.revoke(pool).await?;
            if mcp {
                let preview = prepare(id, true).await?;
                assert!(preview["managed_path"].is_null());
                let receipt = confirm(confirmation(&preview)).await?;
                assert_eq!(receipt["status"], "succeeded", "{receipt}");
            } else {
                assert_eq!(
                    http_delete(deployment, id, false).await?,
                    StatusCode::ACCEPTED
                );
            }
            assert!(!stores.exists());
            assert!(Workspace::find_by_id(pool, id).await?.is_none());
            assert_eq!(
                deployment.git().get_branch_oid(&source, &branch).is_ok(),
                !mcp
            );
        }
        let previous_root = instance.join("previous-worktrees");
        std::fs::create_dir(&previous_root)?;
        let (workspace, dir) =
            create_checkout(pool, &repo, &previous_root, "previous-root").await?;
        assert!(prepare(workspace, false).await.is_err());
        assert_eq!(
            http_delete(deployment, workspace, false).await?,
            StatusCode::ACCEPTED
        );
        assert!(Workspace::find_by_id(pool, workspace).await?.is_none());
        tokio::time::timeout(Duration::from_secs(5), async {
            while dir.exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;

        let (workspace, _) =
            create_checkout(pool, &repo, &previous_root, "missing-previous-root").await?;
        std::fs::remove_dir_all(&previous_root)?;
        assert_eq!(
            http_delete(deployment, workspace, false).await?,
            StatusCode::ACCEPTED
        );
        assert!(Workspace::find_by_id(pool, workspace).await?.is_none());

        let (workspace, dir) = create_checkout(pool, &repo, &base, "locked").await?;
        let preview = prepare(workspace, false).await?;
        let checkout = repo.worktree_dir(&dir);
        cli.git(&source, ["worktree", "lock", checkout.to_str().unwrap()])?;
        let receipt = confirm(confirmation(&preview)).await?;
        assert_eq!(receipt["status"], "failed", "{receipt}");
        assert_eq!(receipt["result"]["error"]["category"], "conflict");
        assert!(Workspace::find_by_id(pool, workspace).await?.is_some());
        assert!(checkout.join("local-only").exists());
        assert!(prepare(workspace, false).await.is_err());

        let (workspace, dir) = create_checkout(pool, &repo, &base, "stale-backlink").await?;
        let checkout = repo.worktree_dir(&dir);
        let admin = git2::Repository::open(&checkout)?.path().to_owned();
        // Only the backlink is stale. The checkout still points to the original Git admin directory.
        std::fs::write(
            admin.join("gitdir"),
            format!("{}\n", source.join(".git").display()),
        )?;
        let preview = prepare(workspace, false).await?;
        let receipt = confirm(confirmation(&preview)).await?;
        assert_eq!(receipt["result"]["database_deleted"], true, "{receipt}");
        assert_eq!(receipt["result"]["outcome"], "partial");
        assert_eq!(receipt["result"]["worktree_cleanup"], "failed");
        assert!(Workspace::find_by_id(pool, workspace).await?.is_none());
        assert!(checkout.join("local-only").exists());
        assert!(admin.join("gitdir").exists());

        // Both entry points must reject overlaps before stopping a DevServer.
        for kind in ["workspace", "registered-repository"] {
            let (workspace, dir) = create_checkout(pool, &repo, &base, kind).await?;
            let preview = prepare(workspace, true).await?;
            let process = create_running_dev_server(pool, workspace).await?;
            match kind {
                "workspace" => {
                    Workspace::create_direct_folder(
                        pool,
                        &CreateWorkspace {
                            branch: "other".into(),
                            name: None,
                        },
                        Uuid::new_v4(),
                        dir.to_str().unwrap(),
                    )
                    .await?;
                }
                "registered-repository" => {
                    Repo::find_or_create(pool, &dir, "overlapping repository").await?;
                }
                _ => {}
            }
            assert_eq!(
                http_delete(deployment, workspace, true).await?,
                StatusCode::CONFLICT,
                "{kind}"
            );
            assert_dev_server_running(pool, process).await?;
            assert!(Workspace::find_by_id(pool, workspace).await?.is_some());
            assert!(repo.worktree_dir(&dir).join("local-only").exists());
            let receipt = confirm(confirmation(&preview)).await?;
            assert_eq!(receipt["status"], "failed", "{kind}: {receipt}");
            assert_eq!(receipt["result"]["error"]["category"], "conflict");
            assert_dev_server_running(pool, process).await?;
            assert!(prepare(workspace, false).await.is_err());
            assert!(Workspace::find_by_id(pool, workspace).await?.is_some());
            assert!(repo.worktree_dir(dir).join("local-only").exists());
            assert!(deployment.git().get_branch_oid(&source, kind).is_ok());
        }

        let mut restricted = remote.clone();
        Arc::make_mut(&mut restricted.config)
            .project_ids
            .remove(&project);
        for (branch, change_on_stop) in [("scope-removed", false), ("branch-changed-on-stop", true)]
        {
            let (workspace, dir) = create_checkout(pool, &repo, &base, branch).await?;
            sqlx::query(
                "INSERT INTO local_workspace_links(workspace_id,issue_id,project_id) VALUES(?,?,?)",
            )
            .bind(workspace)
            .bind(issue)
            .bind(project)
            .execute(pool)
            .await?;
            let preview = prepare(workspace, true).await?;
            let process = create_running_dev_server(pool, workspace).await?;
            let confirmed_by = if change_on_stop {
                let trigger = format!(
                    "CREATE TRIGGER change_workspace_branch_on_stop AFTER UPDATE OF status ON execution_processes
                     WHEN NEW.id=X'{}' AND NEW.status='killed'
                     BEGIN UPDATE workspaces SET branch='changed-after-stop' WHERE id=X'{}'; END",
                    process.simple(), workspace.simple(),
                );
                sqlx::query(sqlx::AssertSqlSafe(trigger))
                    .execute(pool)
                    .await?;
                &remote
            } else {
                let error = call(
                    &restricted,
                    "workspace-delete-fixture".into(),
                    "prepare_workspace_delete",
                    json!({"workspace_id":workspace,"delete_branches":true}),
                )
                .await
                .unwrap_err();
                assert_eq!(
                    errors::diagnostic(&error, false).category,
                    Category::NotFound
                );
                &restricted
            };
            let oid = deployment.git().get_branch_oid(&source, branch)?;
            let receipt = call(
                confirmed_by,
                "workspace-delete-fixture".into(),
                "confirm_workspace_delete",
                confirmation(&preview),
            )
            .await?;
            assert_eq!(receipt["status"], "failed", "{branch}: {receipt}");
            assert_eq!(receipt["result"]["error"]["category"], "conflict");
            let remaining = Workspace::find_by_id(pool, workspace).await?.unwrap();
            if change_on_stop {
                // The new branch proves the stop committed before the second validation.
                assert_eq!(remaining.branch, "changed-after-stop");
            } else {
                assert_dev_server_running(pool, process).await?;
                assert_eq!(remaining.branch, branch);
            }
            assert!(repo.worktree_dir(dir).join("local-only").exists());
            assert_eq!(deployment.git().get_branch_oid(&source, branch)?, oid);
        }
        Ok(())
    }
    fn confirmation(preview: &Value) -> Value {
        json!({"confirmation_token":preview["confirmation_token"],"request_id":Uuid::new_v4()})
    }

    async fn create_running_dev_server(
        pool: &sqlx::SqlitePool,
        workspace: Uuid,
    ) -> anyhow::Result<Uuid> {
        let session = db::models::session::Session::create(
            pool,
            &db::models::session::CreateSession {
                executor: None,
                name: None,
            },
            Uuid::new_v4(),
            workspace,
        )
        .await?;
        let process = Uuid::new_v4();
        sqlx::query("INSERT INTO execution_processes(id,session_id,run_reason,status) VALUES(?,?,'devserver','running')")
            .bind(process).bind(session.id).execute(pool).await?;
        Ok(process)
    }

    async fn assert_dev_server_running(
        pool: &sqlx::SqlitePool,
        process: Uuid,
    ) -> anyhow::Result<()> {
        let execution = db::models::execution_process::ExecutionProcess::find_by_id(pool, process)
            .await?
            .expect("the rejected deletion preserves the execution process");
        assert_eq!(
            execution.status,
            db::models::execution_process::ExecutionProcessStatus::Running
        );
        Ok(())
    }

    async fn create_checkout(
        pool: &sqlx::SqlitePool,
        repo: &Repo,
        base: &std::path::Path,
        branch: &str,
    ) -> anyhow::Result<(Uuid, PathBuf)> {
        let workspace = Workspace::create(
            pool,
            &CreateWorkspace {
                name: None,
                branch: branch.into(),
            },
            Uuid::new_v4(),
        )
        .await?;
        WorkspaceRepo::create_many(
            pool,
            workspace.id,
            &[CreateWorkspaceRepo {
                repo_id: repo.id,
                target_branch: "main".into(),
            }],
        )
        .await?;
        let dir = base.join(format!(
            "{}-{branch}",
            utils::text::short_uuid(&workspace.id)
        ));
        std::fs::create_dir(&dir)?;
        let checkout = repo.worktree_dir(&dir);
        git::GitCli::new().git(
            &repo.path,
            ["worktree", "add", "-b", branch, checkout.to_str().unwrap()],
        )?;
        Workspace::update_container_ref(pool, workspace.id, dir.to_str().unwrap()).await?;
        std::fs::write(checkout.join("local-only"), "fixture")?;
        Ok((workspace.id, dir))
    }

    async fn create_open_pr(pool: &sqlx::SqlitePool, workspace: Uuid) -> Result<(), sqlx::Error> {
        db::models::pull_request::PullRequest::create(
            pool,
            Some(workspace),
            None,
            &format!("https://example.invalid/pr/{workspace}"),
            1,
            "main",
        )
        .await?;
        Ok(())
    }

    async fn http_delete(
        deployment: &DeploymentImpl,
        workspace: Uuid,
        delete_branches: bool,
    ) -> anyhow::Result<StatusCode> {
        Ok(crate::routes::workspaces::router(deployment)
            .with_state(deployment.clone())
            .oneshot(
                Request::delete(format!(
                    "/workspaces/{workspace}?delete_branches={delete_branches}"
                ))
                .body(Body::empty())?,
            )
            .await?
            .status())
    }
}
