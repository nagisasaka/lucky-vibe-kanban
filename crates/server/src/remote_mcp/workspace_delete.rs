//! Permanent deletion uses the standalone HTTP Workspace deletion services.
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::LazyLock,
    time::{Duration, Instant},
};

use anyhow::ensure;
use db::{
    models::{file::AttachmentOwner, workspace::Workspace},
    ui_changes::{UiChange, commit_many},
};
use deployment::Deployment;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use utils::mcp_error::{Category, Outcome};
use uuid::Uuid;
use workspace_manager::{
    WorkspaceDeletionContext, WorkspaceManager, delete_workspace_record_in_transaction,
};

use super::{
    Remote, errors,
    read::{arguments, definition},
};
use crate::{
    error::ApiError,
    middleware::model_loaders::check_workspace_mutation,
    routes::workspaces::core::{
        BranchDeletionTarget, MANAGED_FILES_WARNING, delete_workspace_branches,
        settle_workspace_deletion, workspace_has_open_pr,
    },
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
            "Preview permanent Workspace deletion and obtain a confirmation token. Optionally include its local Git branches. This operation does not delete anything.",
        ),
        definition::<Confirm>(
            "confirm_workspace_delete",
            "Permanently delete the confirmed Workspace using its confirmation token, including its records, execution history, owned attachment originals and LVK-managed working directory. Delete or retain local Git branches according to the confirmed selection. Preserve Project shared storage.",
        ),
    ]
}

struct Prepared {
    owner: String,
    workspace: Uuid,
    membership: (Option<Uuid>, Option<Uuid>),
    managed_path: Option<PathBuf>,
    branches: Option<Vec<BranchDeletionTarget>>,
    expires: Instant,
}
static PREPARED: LazyLock<Mutex<HashMap<Uuid, Prepared>>> = LazyLock::new(Mutex::default);

fn branch_targets(context: &WorkspaceDeletionContext) -> Vec<BranchDeletionTarget> {
    let mut targets = context
        .repositories
        .iter()
        .map(|repo| {
            BranchDeletionTarget::new(
                context.workspace_id,
                repo.id,
                &repo.path,
                &context.branch_name,
            )
        })
        .collect::<Vec<_>>();
    targets.sort_by_key(|target| target.repository_ids);
    targets
}

async fn find_workspace(remote: &Remote, id: Uuid) -> anyhow::Result<Workspace> {
    Workspace::find_by_id(&remote.pool, id)
        .await?
        .ok_or_else(|| errors::rejection(Category::NotFound))
}

pub(super) async fn call(
    remote: &Remote,
    owner: String,
    name: &str,
    input: Value,
) -> anyhow::Result<Value> {
    if name == "prepare_workspace_delete" {
        let a: Prepare = arguments(input)?;
        let deployment = remote
            .runtime
            .as_ref()
            .and_then(|runtime| runtime.deployment())
            .ok_or_else(|| errors::rejection(Category::Unavailable))?;
        let _admission = services::services::integration_admission::MUTATIONS
            .lock()
            .await;
        let _lifecycle = services::services::workspace_lifecycle::lock(a.workspace_id).await;
        let membership = remote.workspace_membership(a.workspace_id).await?;
        let ws = find_workspace(remote, a.workspace_id).await?;
        check_workspace_mutation(&remote.pool, &ws, false, false).await?;
        let managed = deployment
            .workspace_manager()
            .load_managed_workspace(ws.clone())
            .await?;
        let mut context = managed.prepare_deletion_context().await?;
        validate_workspace_deletion_path(&mut *remote.pool.acquire().await?, &ws, &mut context)
            .await?;
        let branches = a.delete_branches.then(|| branch_targets(&context));
        let (runs, attachments): (i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM agent_runs WHERE workspace_id=?1),
                    (SELECT COUNT(*) FROM attachments WHERE workspace_id=?1 AND deleted_at IS NULL)"
        ).bind(ws.id).fetch_one(&remote.pool).await?;
        let token = Uuid::new_v4();
        let result = json!({
            "workspace_id":ws.id,"name":ws.name,"branch":ws.branch,"managed_path":context.workspace_dir,
            "session_count":context.session_ids.len(),"run_count":runs,"attachment_count":attachments,
            "confirmation_token":token,"expires_at":chrono::Utc::now()+chrono::Duration::minutes(10),
            "delete_branches":a.delete_branches,"branches":branches.as_deref().unwrap_or_default(),
            "managed_files_warning":context.workspace_dir.is_some().then_some(MANAGED_FILES_WARNING),
            "message":if a.delete_branches {"Confirm permanent removal of the Workspace and the listed local branches. External folders are kept."} else {"Confirm permanent removal of this Workspace and its history. Keep Git branches and external folders."}
        });
        let mut tokens = PREPARED.lock().await;
        tokens.retain(|_, p| p.expires > Instant::now());
        tokens.insert(
            token,
            Prepared {
                owner,
                workspace: ws.id,
                membership,
                managed_path: context.workspace_dir,
                branches,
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
    let (id, project, targets) = PREPARED
        .lock()
        .await
        .get(&a.confirmation_token)
        .filter(|p| p.owner == owner && p.expires > Instant::now())
        .map(|p| {
            let mut targets = json!({"workspace_id":p.workspace});
            if let Some(branches) = &p.branches {
                targets["branches"] = json!(branches);
            }
            (p.workspace, p.membership.0, targets)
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
            match execute_delete(&owned, &owner, id, token).await {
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

async fn execute_delete(
    remote: &Remote,
    owner: &str,
    id: Uuid,
    token: Uuid,
) -> anyhow::Result<Value> {
    let deployment = remote
        .runtime
        .as_ref()
        .and_then(|runtime| runtime.deployment())
        .ok_or_else(|| errors::rejection(Category::Unavailable))?;
    let _admission = services::services::integration_admission::MUTATIONS
        .lock()
        .await;
    let _lifecycle = services::services::workspace_lifecycle::lock(id).await;
    let prepared = PREPARED
        .lock()
        .await
        .remove(&token)
        .ok_or_else(|| errors::rejection(Category::Conflict))?;
    ensure!(
        prepared.owner == owner && prepared.expires > Instant::now(),
        errors::rejection(Category::Conflict)
    );
    let ws = find_workspace(remote, id).await?;
    check_workspace_mutation(&remote.pool, &ws, false, false).await?;
    ensure!(
        remote.workspace_membership(id).await? == prepared.membership,
        errors::rejection(Category::Conflict)
    );
    let managed = deployment
        .workspace_manager()
        .load_managed_workspace(ws)
        .await?;
    let mut context = managed.prepare_deletion_context().await?;
    validate_prepared_deletion(
        &mut *remote.pool.acquire().await?,
        &managed.workspace,
        &prepared,
        &mut context,
    )
    .await?;
    settle_workspace_deletion(&deployment, id).await?;
    let mut tx = remote.pool.begin_with("BEGIN IMMEDIATE").await?;
    // Preserve the existing check against registrations made before the DB deletion.
    validate_prepared_deletion(&mut tx, &managed.workspace, &prepared, &mut context).await?;
    ensure!(
        remote.workspace_membership_on(&mut tx, id).await? == prepared.membership,
        errors::rejection(Category::Conflict)
    );
    let has_open_pr = prepared.branches.is_some() && workspace_has_open_pr(&mut tx, id).await?;
    delete_workspace_record_in_transaction(&mut tx, id)
        .await
        .map_err(crate::error::ApiError::from)?;
    commit_many(
        tx,
        &remote.pool,
        [UiChange::All, UiChange::WorkspaceSessions(id)],
    )
    .await
    .map_err(|error| {
        if db::commit_definitely_rejected(&error) {
            anyhow::Error::from(error)
        } else {
            errors::unknown()
        }
    })?;

    let originals = deployment
        .file()
        .cleanup_originals(Some(AttachmentOwner::Workspace(id)));
    let (cleanup, originals) = tokio::join!(
        WorkspaceManager::cleanup_workspace_deletion(&context),
        originals,
    );
    let branches = prepared
        .branches
        .is_some()
        .then(|| delete_workspace_branches(&context, has_open_pr));
    let partial = cleanup.worktree_error.is_some()
        || !cleanup.session_errors.is_empty()
        || originals.is_err()
        || branches
            .as_ref()
            .is_some_and(|branches| branches.iter().any(|branch| branch.status == "failed"));
    Ok(json!({
        "workspace_id":id,"database_deleted":true,
        "outcome":if partial { "partial" } else { "completed" },
        "worktree_cleanup":if cleanup.worktree_error.is_none() { "completed" } else { "failed" },
        "session_cleanup":if cleanup.session_errors.is_empty() { "completed" } else { "failed" },
        "cleanup_errors":cleanup.session_errors.into_iter().chain(cleanup.worktree_error).collect::<Vec<_>>(),
        "branches":branches.unwrap_or_default(),
        "original_cleanup":if originals.is_ok() { "completed" } else { "pending_retry" }
    }))
}

async fn validate_workspace_deletion_path(
    conn: &mut sqlx::SqliteConnection,
    workspace: &Workspace,
    context: &mut WorkspaceDeletionContext,
) -> Result<(), ApiError> {
    use worktree_manager::WorktreeManager;

    use crate::routes::local_remote::issue_delete::{
        checkouts_match, owned_container_path, registered_path_conflict,
    };

    if context.workspace_dir.is_none() {
        return Ok(());
    }
    let unowned = || ApiError::Conflict("Cannot verify the owned Workspace path".into());
    let base = WorktreeManager::get_worktree_base_dir_read_only()?;
    let path = owned_container_path(workspace, &context.repositories, &base).ok_or_else(unowned)?;
    if !checkouts_match(&context.repositories, &path, None) {
        return Err(unowned());
    }
    if registered_path_conflict(conn, workspace.id, &path)
        .await?
        .is_some()
    {
        return Err(ApiError::Conflict(
            "Workspace path is referenced elsewhere".into(),
        ));
    }
    context.workspace_dir = Some(path);
    Ok(())
}

async fn validate_prepared_deletion(
    conn: &mut sqlx::SqliteConnection,
    workspace: &Workspace,
    prepared: &Prepared,
    context: &mut WorkspaceDeletionContext,
) -> anyhow::Result<()> {
    validate_workspace_deletion_path(conn, workspace, context).await?;
    ensure!(
        context.workspace_dir == prepared.managed_path
            && prepared
                .branches
                .as_ref()
                .is_none_or(|approved| *approved == branch_targets(context)),
        errors::rejection_with_message(
            Category::Conflict,
            "Deletion targets changed; prepare again"
        )
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use db::models::{
        repo::Repo,
        workspace::CreateWorkspace,
        workspace_repo::{CreateWorkspaceRepo, WorkspaceRepo},
    };
    use tower::ServiceExt;

    use super::*;
    use crate::DeploymentImpl;

    #[tokio::test]
    #[ignore = "requires an empty, isolated LVK_INSTANCE_DIR"]
    async fn workspace_mcp_deletion_matches_http_branch_selection() -> anyhow::Result<()> {
        let instance = PathBuf::from(std::env::var("LVK_INSTANCE_DIR")?);
        ensure!(
            instance.is_absolute()
                && instance.file_name().is_some_and(|name| name
                    .to_string_lossy()
                    .starts_with("lvk701-workspace-delete-"))
                && !instance.join("data/db.v2.sqlite").exists()
        );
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
        let remote = Remote {
            environment: None,
            launch: None,
            runtime: Some(Arc::new(super::super::runtime_write::ExistingRuntime(
                deployment.clone(),
            ))),
            process_instance: Uuid::new_v4(),
            pool: pool.clone(),
            config: Arc::new(super::super::tests::config()),
        };
        let owner = "workspace-delete-fixture";

        let base = worktree_manager::WorktreeManager::get_worktree_base_dir();
        std::fs::create_dir_all(&base)?;
        for (delete_branches, open_pr) in [(false, false), (true, false), (true, true)] {
            for mcp in [false, true] {
                let branch = format!("test-{mcp}-{delete_branches}-{open_pr}");
                let (workspace, dir) = create_checkout(pool, &repo, &base, &branch).await?;
                if !delete_branches {
                    cli.git(&repo.worktree_dir(&dir), ["checkout", "--detach"])?;
                }

                if mcp {
                    let preview = call(
                        &remote,
                        owner.into(),
                        "prepare_workspace_delete",
                        json!({"workspace_id":workspace,"delete_branches":delete_branches}),
                    )
                    .await?;
                    assert_eq!(
                        preview["branches"].as_array().unwrap().len(),
                        usize::from(delete_branches)
                    );
                    let confirm = json!({"confirmation_token":preview["confirmation_token"],"request_id":Uuid::new_v4()});
                    if open_pr {
                        create_open_pr(pool, workspace).await?;
                    }
                    let receipt = call(
                        &remote,
                        owner.into(),
                        "confirm_workspace_delete",
                        confirm.clone(),
                    )
                    .await?;
                    assert_eq!(receipt["status"], "succeeded", "{receipt}");
                    assert_eq!(receipt["result"]["worktree_cleanup"], "completed");
                    if delete_branches {
                        assert_eq!(
                            receipt["result"]["branches"][0]["status"],
                            if open_pr { "retained" } else { "deleted" }
                        );
                    }
                    assert_eq!(
                        call(&remote, owner.into(), "confirm_workspace_delete", confirm).await?,
                        receipt
                    );
                } else {
                    if open_pr {
                        create_open_pr(pool, workspace).await?;
                    }
                    assert_eq!(
                        http_delete(deployment, workspace, delete_branches && !open_pr).await?,
                        StatusCode::ACCEPTED
                    );
                }

                assert!(Workspace::find_by_id(pool, workspace).await?.is_none());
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
        let previous_root = instance.join("previous-worktrees");
        std::fs::create_dir(&previous_root)?;
        let (workspace, dir) =
            create_checkout(pool, &repo, &previous_root, "previous-root").await?;
        assert!(
            call(
                &remote,
                owner.into(),
                "prepare_workspace_delete",
                json!({"workspace_id":workspace}),
            )
            .await
            .is_err()
        );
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
        let input = json!({"workspace_id":workspace});
        let preview = call(
            &remote,
            owner.into(),
            "prepare_workspace_delete",
            input.clone(),
        )
        .await?;
        let checkout = repo.worktree_dir(&dir);
        cli.git(&source, ["worktree", "lock", checkout.to_str().unwrap()])?;
        let confirm =
            json!({"confirmation_token":preview["confirmation_token"],"request_id":Uuid::new_v4()});
        let receipt = call(&remote, owner.into(), "confirm_workspace_delete", confirm).await?;
        assert_eq!(receipt["status"], "failed", "{receipt}");
        assert_eq!(receipt["result"]["error"]["category"], "conflict");
        assert!(Workspace::find_by_id(pool, workspace).await?.is_some());
        assert!(checkout.join("local-only").exists());
        assert!(
            call(&remote, owner.into(), "prepare_workspace_delete", input)
                .await
                .is_err()
        );

        let (workspace, dir) = create_checkout(pool, &repo, &base, "stale-backlink").await?;
        let checkout = repo.worktree_dir(&dir);
        let admin = git2::Repository::open(&checkout)?.path().to_owned();
        // Only the backlink is stale. The checkout still points to the original Git admin directory.
        std::fs::write(
            admin.join("gitdir"),
            format!("{}\n", source.join(".git").display()),
        )?;
        let preview = call(
            &remote,
            owner.into(),
            "prepare_workspace_delete",
            json!({"workspace_id":workspace}),
        )
        .await?;
        let confirm =
            json!({"confirmation_token":preview["confirmation_token"],"request_id":Uuid::new_v4()});
        let receipt = call(&remote, owner.into(), "confirm_workspace_delete", confirm).await?;
        assert_eq!(receipt["result"]["database_deleted"], true, "{receipt}");
        assert_eq!(receipt["result"]["outcome"], "partial");
        assert_eq!(receipt["result"]["worktree_cleanup"], "failed");
        assert!(Workspace::find_by_id(pool, workspace).await?.is_none());
        assert!(checkout.join("local-only").exists());
        assert!(admin.join("gitdir").exists());

        // Introduce overlaps after prepare so MCP confirmation checks before stopping DevServers.
        for kind in ["workspace", "registered-repository"] {
            let (workspace, dir) = create_checkout(pool, &repo, &base, kind).await?;
            let input = json!({"workspace_id":workspace});
            let preview = call(
                &remote,
                owner.into(),
                "prepare_workspace_delete",
                input.clone(),
            )
            .await;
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
            let preview = preview?;
            let confirm = json!({"confirmation_token":preview["confirmation_token"],"request_id":Uuid::new_v4()});
            let receipt = call(&remote, owner.into(), "confirm_workspace_delete", confirm).await?;
            assert_eq!(receipt["status"], "failed", "{kind}: {receipt}");
            assert_eq!(receipt["result"]["error"]["category"], "conflict");
            assert_dev_server_running(pool, process).await?;
            assert!(
                call(&remote, owner.into(), "prepare_workspace_delete", input)
                    .await
                    .is_err()
            );
            assert!(Workspace::find_by_id(pool, workspace).await?.is_some());
            assert!(repo.worktree_dir(dir).join("local-only").exists());
        }
        Ok(())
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
