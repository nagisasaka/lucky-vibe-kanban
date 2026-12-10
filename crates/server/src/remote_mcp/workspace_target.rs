use anyhow::ensure;
use db::ui_changes::{UiChange, commit};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use services::services::{integration_admission::MUTATIONS, workspace_lifecycle};
use utils::mcp_error::{Category, Outcome};
use uuid::Uuid;

use super::{
    Remote,
    auth::Principal,
    errors,
    read::{arguments, definition},
};
use crate::routes::workspaces::git::change_target_in;

const NAME: &str = "change_workspace_target_branch";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    /// Workspace directly linked to an Issue in an accessible Project.
    workspace_id: Uuid,
    /// Repository used by this Workspace.
    repository_id: Uuid,
    /// Local branch name returned by list_repository_branches.
    target_branch: String,
    request_id: Uuid,
}

pub(super) fn tool() -> rmcp::model::Tool {
    let mut tool = serde_json::to_value(definition::<Args>(
        NAME,
        "Change a Workspace Repository's target branch without rebasing or merging. Use list_repository_branches to find local branches and list_merge_statuses to read the current target. Wait for Workspace Runs and conflicting Git operations to finish before changing the target.",
    )).expect("target branch tool");
    tool["annotations"] = json!({"readOnlyHint":false,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false});
    tool["_meta"] =
        json!({"securitySchemes":[{"type":"oauth2","scopes":["lvk:read","lvk:write"]}]});
    serde_json::from_value(tool).expect("target branch tool")
}

pub(super) async fn call(
    remote: &Remote,
    principal: &Principal,
    input: Value,
) -> anyhow::Result<Value> {
    ensure!(
        principal.allows("lvk:read") && principal.allows("lvk:write"),
        errors::rejection(Category::Permission)
    );
    let args: Args = arguments(input.clone())?;
    let owner = remote.principal_key(principal);
    let store = remote.operations();
    if let Some(receipt) = store.replay(&owner, args.request_id, NAME, &input).await? {
        if let Some(project) = receipt.project_id {
            remote.require_project(project).await?;
        }
        return Ok(remote.receipt_value(receipt));
    }
    let (Some(project), Some(issue)) = remote.workspace_membership(args.workspace_id).await? else {
        return Err(errors::rejection(Category::NotFound));
    };
    remote.require_project(project).await?;
    let owned = remote.clone();
    let receipt = store
        .submit_and_wait(
            owner,
            args.request_id,
            project,
            NAME.into(),
            input,
            json!({"workspace_id":args.workspace_id,"repository_id":args.repository_id}),
            move |operation| async move {
                let result = async {
                    let _admission = MUTATIONS.lock().await;
                    let _lifecycle = workspace_lifecycle::lock(args.workspace_id).await;
                    let mut tx = owned.pool.begin_with("BEGIN IMMEDIATE").await?;
                    ensure!(
                        owned
                            .workspace_membership_on(&mut tx, args.workspace_id)
                            .await?
                            == (Some(project), Some(issue)),
                        errors::rejection(Category::Conflict)
                    );
                    owned.require_project_on(&mut tx, project).await?;
                    let changed = change_target_in(
                        &mut tx,
                        &git::GitService::new(),
                        args.workspace_id,
                        args.repository_id,
                        &args.target_branch,
                        true,
                    )
                    .await?;
                    let result = json!({
                        "workspace_id":args.workspace_id,
                        "repository_id":args.repository_id,
                        "target_branch":changed.new_target_branch,
                        "git_status":if changed.status.is_some() {"observed"} else {"unavailable"},
                        "ahead_behind":changed.status
                    });
                    owned
                        .operations()
                        .succeed_in(&mut tx, operation, &result)
                        .await?;
                    commit(tx, &owned.pool, UiChange::Workspaces)
                        .await
                        .map_err(|e| {
                            if db::commit_definitely_rejected(&e) {
                                anyhow::Error::from(e)
                            } else {
                                errors::unknown()
                            }
                        })?;
                    Ok::<_, anyhow::Error>(result)
                }
                .await;
                match result {
                    Ok(value) => ("succeeded", value),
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
            },
        )
        .await?;
    Ok(remote.receipt_value(receipt))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use db::models::workspace_repo::WorkspaceRepo;

    use super::*;

    #[tokio::test]
    async fn workspace_target_requires_authorization_and_replays_the_saved_result() {
        let (_root, pool, ws, repo, session) =
            crate::routes::workspaces::archive::tests::fixture().await;
        let project = Uuid::new_v4();
        let issue = Uuid::new_v4();
        let status = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,name,key) VALUES(?,'Retarget fixture','RET')")
            .bind(project)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO local_project_statuses(id,project_id,name,color,sort_order,kind) VALUES(?,?,'Ready','blue',0,'ready')")
            .bind(status).bind(project).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO local_issues(id,project_id,issue_number,simple_id,status_id,title,sort_order) VALUES(?,?,1,'RET-1',?,'Retarget fixture',0)")
            .bind(issue).bind(project).bind(status).execute(&pool).await.unwrap();
        let mut config = super::super::tests::config();
        config.project_ids = [project].into();
        let remote = Remote {
            config: Arc::new(config),
            pool: pool.clone(),
            process_instance: Uuid::new_v4(),
            launch: None,
            runtime: None,
            environment: None,
        };
        let principal = Principal {
            subject: "retarget-owner".into(),
            scopes: ["lvk:read".into(), "lvk:write".into()].into(),
        };
        let input = |repo_id, branch: &str| {
            json!({
                "workspace_id":ws.id, "repository_id":repo_id,
                "target_branch":branch, "request_id":Uuid::new_v4()
            })
        };
        assert!(
            call(&remote, &principal, input(repo.id, "main"))
                .await
                .is_err()
        );
        sqlx::query(
            "INSERT INTO local_workspace_links(workspace_id,issue_id,project_id) VALUES(?,?,?)",
        )
        .bind(ws.id)
        .bind(issue)
        .bind(project)
        .execute(&pool)
        .await
        .unwrap();
        let read = Principal {
            subject: principal.subject.clone(),
            scopes: ["lvk:read".into()].into(),
        };
        assert!(call(&remote, &read, input(repo.id, "main")).await.is_err());
        let git = git::GitService::new();
        let cli = git::GitCli::new();
        let source = git.get_branch_oid(&repo.path, &ws.branch).unwrap();
        cli.git(&repo.path, ["branch", "experiment", &source])
            .unwrap();
        cli.git(
            &repo.path,
            ["update-ref", "refs/remotes/origin/remote-only", &source],
        )
        .unwrap();
        for (repo_id, branch) in [
            (Uuid::new_v4(), "main"),
            (repo.id, "missing"),
            (repo.id, "origin/remote-only"),
        ] {
            let result = call(&remote, &principal, input(repo_id, branch))
                .await
                .unwrap();
            assert_eq!(result["status"], "failed", "{result}");
        }
        let run = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_runs(id,session_id,workspace_id,request_id,idempotency_key,correlation_id,schema_version,payload_version,runtime_profile_id,provider_id,workspace_mode,workspace_path,status,request_envelope)
            VALUES(?,?,?,?,?,?,1,1,'fixture','fixture','shared_workspace',?,'running','{}')")
            .bind(run).bind(session.id).bind(ws.id).bind(Uuid::new_v4()).bind(run.to_string())
            .bind(run).bind(ws.container_ref.as_ref().unwrap()).execute(&pool).await.unwrap();
        let blocked = call(&remote, &principal, input(repo.id, "experiment"))
            .await
            .unwrap();
        assert_eq!(blocked["status"], "failed", "{blocked}");
        sqlx::query("DELETE FROM agent_runs WHERE id=?")
            .bind(run)
            .execute(&pool)
            .await
            .unwrap();
        let reservation = Uuid::new_v4();
        sqlx::query("INSERT INTO integration_runs(id,request_key,project_id,repository_id,storage_identity,target_ref,status,payload) VALUES(?,?,?,?,?,'refs/heads/main','queued','{}')")
            .bind(reservation).bind(reservation.to_string()).bind(project).bind(repo.id)
            .bind(git.storage_identity(&repo.path).unwrap().to_str().unwrap()).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO integration_reservations VALUES('workspace',?,?)")
            .bind(db::models::integration::resource_key(ws.id))
            .bind(reservation)
            .execute(&pool)
            .await
            .unwrap();
        let blocked = call(&remote, &principal, input(repo.id, "experiment"))
            .await
            .unwrap();
        assert_eq!(blocked["status"], "failed", "{blocked}");
        sqlx::query("DELETE FROM integration_reservations WHERE run_id=?")
            .bind(reservation)
            .execute(&pool)
            .await
            .unwrap();

        let checkout = repo.worktree_dir(ws.container_ref.as_ref().unwrap());
        let merge_head = cli
            .git(
                &checkout,
                [
                    "rev-parse",
                    "--path-format=absolute",
                    "--git-path",
                    "MERGE_HEAD",
                ],
            )
            .unwrap();
        std::fs::write(merge_head.trim(), format!("{source}\n")).unwrap();
        let blocked = call(&remote, &principal, input(repo.id, "experiment"))
            .await
            .unwrap();
        assert_eq!(blocked["status"], "failed", "{blocked}");
        std::fs::remove_file(merge_head.trim()).unwrap();

        cli.git(&checkout, ["bisect", "start", "--no-checkout"])
            .unwrap();
        let blocked = call(&remote, &principal, input(repo.id, "experiment"))
            .await
            .unwrap();
        assert_eq!(blocked["status"], "failed", "{blocked}");
        cli.git(&checkout, ["bisect", "reset"]).unwrap();

        let first = input(repo.id, "experiment");
        let result = call(&remote, &principal, first.clone()).await.unwrap();
        assert_eq!(result["result"]["target_branch"], "experiment", "{result}");
        assert_eq!(result["result"]["git_status"], "observed");
        let statuses = super::super::merge_read::call(
            &remote,
            "list_merge_statuses",
            json!({"workspace_id":ws.id,"repository_id":repo.id}),
        )
        .await
        .unwrap();
        assert_eq!(
            statuses["items"][0]["target_branch"], "experiment",
            "{statuses}"
        );
        assert_eq!(git.get_branch_oid(&repo.path, &ws.branch).unwrap(), source);
        let second = call(&remote, &principal, input(repo.id, "main"))
            .await
            .unwrap();
        assert_eq!(second["result"]["target_branch"], "main", "{second}");
        assert_eq!(
            call(&remote, &principal, first.clone()).await.unwrap(),
            result
        );
        assert_eq!(
            WorkspaceRepo::find_by_workspace_and_repo_id(&pool, ws.id, repo.id)
                .await
                .unwrap()
                .unwrap()
                .target_branch,
            "main"
        );
        let mut changed_input = first;
        changed_input["target_branch"] = json!("main");
        assert!(call(&remote, &principal, changed_input).await.is_err());

        // A checkout can be absent on a released workspace. Saving a valid
        // target succeeds even when its old source ref cannot be observed.
        sqlx::query("UPDATE workspaces SET branch='unavailable-source',archived=1,worktree_deleted=1 WHERE id=?")
            .bind(ws.id).execute(&pool).await.unwrap();
        let result = call(&remote, &principal, input(repo.id, "experiment"))
            .await
            .unwrap();
        assert_eq!(result["status"], "succeeded", "{result}");
        assert_eq!(result["result"]["target_branch"], "experiment");
        assert_eq!(result["result"]["git_status"], "unavailable");
        assert!(result["result"]["ahead_behind"].is_null());
    }
}
