//! Repository Wiki is an adapter over UI admission and retained publication
//! evidence. An MCP receipt settles admission, never the agent or publication.
use anyhow::ensure;
use db::models::{
    agent_runtime::AgentRunRecord,
    repo::Repo,
    workspace::Workspace,
    workspace_usage::{OPENWIKI_SYNC, WorkspaceExecutionTerminalStatus},
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use utils::{mcp_error::Category, repository_wiki::RepositoryWikiStatus};
use uuid::Uuid;

use super::{
    Remote,
    auth::Principal,
    read::{arguments, definition},
};
use crate::{
    DeploymentImpl,
    routes::{local_remote, openwiki},
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    project_id: Option<Uuid>,
    /// Repository ID. Supplying project_id constrains repository membership.
    repository_id: Uuid,
}

#[derive(Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SyncArgs {
    pub project_id: Uuid,
    pub repository_id: Uuid,
    /// Keep the original key and input on retry. Check get_operation for admission and get_run(section=wiki_result) for publication evidence.
    pub request_id: Uuid,
    /// Exact target branch returned by get_wiki_status.
    pub expected_target_branch: String,
    /// Exact source HEAD returned by get_wiki_status.
    pub expected_source_commit: String,
    /// Omit for current-source reconciliation, as in Repository settings.
    pub from_commit: Option<String>,
}

pub(super) fn tools() -> Vec<rmcp::model::Tool> {
    let mut sync = serde_json::to_value(definition::<SyncArgs>("sync_wiki",
        "Synchronize a repository's existing openWiki with its source code. Specify from_commit to synchronize changes since that commit. This operation does not initialize a missing Wiki.")).unwrap();
    sync["annotations"] = json!({"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":true});
    sync["_meta"] =
        json!({"securitySchemes":[{"type":"oauth2","scopes":["lvk:read","lvk:write"]}]});
    vec![
        definition::<ReadArgs>(
            "get_wiki_status",
            "Read a repository's openWiki status, including the target branch, latest source commit, Wiki presence, and maintenance activity.",
        ),
        serde_json::from_value(sync).unwrap(),
    ]
}

pub(super) async fn require_repository(
    remote: &Remote,
    project: Uuid,
    repository: Uuid,
) -> anyhow::Result<()> {
    remote.require_project(project).await?;
    ensure!(
        local_remote::project_associated_repository_ids(&remote.pool, project)
            .await?
            .contains(&repository),
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Permission,
            "Repository does not belong to this Project"
        )
    );
    Ok(())
}

pub(super) async fn call(
    remote: &Remote,
    principal: &Principal,
    name: &str,
    input: Value,
) -> anyhow::Result<Value> {
    ensure!(
        principal.allows("lvk:read"),
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Permission,
            "Read permission required"
        )
    );
    if name == "sync_wiki" {
        ensure!(
            principal.allows("lvk:write"),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Permission,
                "Write permission required"
            )
        );
        let args: SyncArgs = arguments(input.clone())?;
        require_repository(remote, args.project_id, args.repository_id).await?;
        ensure!(
            args.expected_source_commit.len() == 40
                && args
                    .expected_source_commit
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit()),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "Read the exact current source commit before synchronizing"
            )
        );
        ensure!(
            !args.expected_target_branch.is_empty() && args.expected_target_branch.len() <= 1024,
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "Read the saved target branch before synchronizing"
            )
        );
        ensure!(
            args.from_commit
                .as_ref()
                .is_none_or(|value| (4..=40).contains(&value.len())
                    && value.bytes().all(|b| b.is_ascii_hexdigit())),
            super::errors::rejection_with_message(
                utils::mcp_error::Category::Validation,
                "Use a commit SHA for from_commit"
            )
        );
        let launch = remote
            .launch
            .clone()
            .ok_or_else(|| super::errors::rejection(Category::Unavailable))?;
        let owned = remote.clone();
        let receipt = remote.operations().submit(
            remote.principal_key(principal), args.request_id, args.project_id, name.into(), input,
            json!({"repository_id":args.repository_id}), move |_| async move {
                if let Err(error) = require_repository(&owned, args.project_id, args.repository_id).await {
                    return ("failed", json!({"code":"repository_unavailable","message":super::errors::message(&error)}));
                }
                match launch.wiki_sync(args).await {
                    Ok(value) => ("succeeded", value),
                    // Preparation may already have reserved a writer. Never
                    // replay an unknown outcome or classify it as safe to retry.
                    Err(error) => ("uncertain", json!({"code":"wiki_admission_not_confirmed","message":super::errors::message(&error),"next_action":"Read get_wiki_status and inspect its maintenance execution before any new request; reuse this request_id for receipt recovery","wiki_complete":false})),
                }
            }).await?;
        return Ok(remote.receipt_value(receipt));
    }
    ensure!(
        name == "get_wiki_status",
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Validation,
            "Unknown Wiki tool"
        )
    );
    let args: ReadArgs = arguments(input)?;
    if let Some(project) = args.project_id {
        require_repository(remote, project, args.repository_id).await?;
    } else {
        // Status belongs to the repository. Any visible association authorizes the same read.
        let mut visible = false;
        for &project in &remote.config.project_ids {
            if local_remote::project_associated_repository_ids(&remote.pool, project)
                .await?
                .contains(&args.repository_id)
            {
                remote.require_project(project).await?;
                visible = true;
                break;
            }
        }
        ensure!(visible, super::errors::rejection(Category::Permission));
    }
    remote
        .launch
        .as_ref()
        .ok_or_else(|| super::errors::rejection(Category::Unavailable))?
        .wiki_status(args.repository_id)
        .await
}

pub(super) async fn status(deployment: &DeploymentImpl, repository: Uuid) -> anyhow::Result<Value> {
    let (state, head) = openwiki::status_snapshot(deployment, repository).await?;
    Ok(status_value(repository, &state, head))
}

fn status_value(
    repository: Uuid,
    view: &openwiki::RepositoryDocumentation,
    head: Option<String>,
) -> Value {
    let state = &view.state;
    let mut value = json!({"repository_id":repository,"enabled":state.openwiki_enabled(),"status":view.status,
        "target_branch":state.target_branch,"current_source_commit":head,"wiki_exists":view.wiki_exists,
        "active_run_id":state.active_run_id,"maintenance_workspace_id":state.maintenance_workspace_id,
        "maintenance_session_id":state.maintenance_session_id,"operation":state.active_source_commit.as_ref().map(|_| state.active_operation),
        "active_source_commit":state.active_source_commit,"active_sync_scope":state.active_sync_scope,
        "unverified_before":state.unverified_before,"error_code":state.error.as_deref().map(failure_code),
        "consistency":"live; admission rechecks branch and source under the existing writer lock"});
    if view.status == RepositoryWikiStatus::Unconfirmed {
        value["next_action"] = json!(
            "Inspect the existing execution; the next explicit Wiki operation checks the previous result"
        );
    }
    value
}

pub(super) async fn sync(deployment: &DeploymentImpl, args: SyncArgs) -> anyhow::Result<Value> {
    let state = openwiki::sync_checked(
        deployment,
        args.repository_id,
        openwiki::SyncRepositoryWiki {
            initialize: None,
            project_id: Some(args.project_id),
            from_commit: args.from_commit,
        },
        &args.expected_target_branch,
        &args.expected_source_commit,
    )
    .await?;
    Ok(
        json!({"repository_id":args.repository_id,"workspace_id":state.maintenance_workspace_id,
        "session_id":state.maintenance_session_id,"agent_run_id":state.active_run_id,
        "target_branch":state.target_branch,"source_commit":state.active_source_commit,"scope":state.active_sync_scope,
        "execution_accepted":true,"wiki_complete":false,"next_tool":"get_run","section":"wiki_result"}),
    )
}

// Explicit, bounded public diagnostics; private paths/provider logs never leave
// the host. Detailed retained evidence remains in the existing execution UI.
fn failure_code(error: &str) -> &'static str {
    if error.contains("source") || error.contains("Source") {
        "source_validation_failed"
    } else if error.contains("audit") || error.contains("completion") || error.contains("finish") {
        "completion_evidence_failed"
    } else if error.contains("publish") || error.contains("publication") {
        "publication_failed"
    } else {
        "reconciliation_failed"
    }
}

pub(super) async fn execution_result(
    remote: &Remote,
    workspace: Uuid,
    run_id: Uuid,
) -> anyhow::Result<Value> {
    let ws = Workspace::find_by_id(&remote.pool, workspace)
        .await?
        .ok_or_else(|| super::errors::rejection(Category::NotFound))?;
    let owner = ws
        .execution_owner
        .as_ref()
        .ok_or_else(|| super::errors::rejection(Category::NotFound))?;
    ensure!(
        owner.kind == OPENWIKI_SYNC
            && owner.repository_id.is_some()
            && owner.run_id == Some(run_id),
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Conflict,
            "Wiki execution identity mismatch"
        )
    );
    let run = AgentRunRecord::find(&remote.pool, run_id)
        .await?
        .ok_or_else(|| super::errors::rejection(Category::NotFound))?;
    ensure!(
        run.workspace_id == workspace,
        super::errors::rejection_with_message(
            utils::mcp_error::Category::Conflict,
            "Wiki AgentRun workspace mismatch"
        )
    );
    let repository = owner
        .repository_id
        .ok_or_else(|| super::errors::rejection(Category::NotFound))?;
    let repo = Repo::find_by_id(&remote.pool, repository)
        .await?
        .ok_or_else(|| super::errors::rejection(Category::NotFound))?;
    let mut value = execution_evidence(
        &remote.pool,
        repo.id,
        run_id,
        run.status,
        owner.result.as_ref(),
    )
    .await?;
    value["workspace_id"] = json!(workspace);
    Ok(value)
}

async fn execution_evidence(
    pool: &sqlx::SqlitePool,
    repository: Uuid,
    run_id: Uuid,
    agent_status: executors::runtime::AgentRunStatus,
    result: Option<&db::models::workspace_usage::WorkspaceExecutionResult>,
) -> anyhow::Result<Value> {
    let state = db::models::repository_wiki::find(pool, repository)
        .await?
        .ok_or_else(|| super::errors::rejection(Category::Unavailable))?;
    let publication = db::models::repository_wiki::publication(pool, repository, run_id).await?;
    let finalizing = state.active_run_id == Some(run_id);
    let complete = agent_status == executors::runtime::AgentRunStatus::Succeeded
        && !finalizing
        && publication.is_some()
        && result
            .is_some_and(|result| result.status == WorkspaceExecutionTerminalStatus::Succeeded);
    let mut value = json!({"agent_run_id":run_id,"agent_status":agent_status,
        "wiki_complete":complete,"host_finalizing":finalizing,"publication_checkpoint":publication,
        "wiki_commit":result.and_then(|result| result.wiki_commit.as_ref()),
        "no_op":result.map(|result| result.no_op),
        "reconciliation_status":result.map(|result| result.status),
        "error_code":result.and_then(|result| result.error.as_deref()).map(failure_code)});
    if !complete {
        value["next_action"] = json!(if finalizing || result.is_none() {
            "Inspect the existing execution. If its writer stopped, an explicit Sync checks its outcome before accepting a retry"
        } else {
            "Inspect the retained failure and refresh get_wiki_status."
        });
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use db::models::workspace_usage::WorkspaceExecutionResult;
    use executors::runtime::AgentRunStatus;
    use utils::repository_wiki::{DocumentationMode, DocumentationState, WikiPublication};

    use super::*;

    #[test]
    fn only_unconfirmed_wiki_status_includes_recovery_guidance() {
        use RepositoryWikiStatus::*;
        for status in [
            Unconfirmed,
            Initializing,
            Disabled,
            Uninitialized,
            Available,
        ] {
            let state = openwiki::RepositoryDocumentation {
                status,
                wiki_exists: status == Available,
                state: DocumentationState {
                    documentation_mode: if status == Disabled {
                        DocumentationMode::Disabled
                    } else {
                        DocumentationMode::OpenWiki
                    },
                    active_run_id: (status == Initializing).then(Uuid::new_v4),
                    ..DocumentationState::defaults_for_branch(Some("main".into()))
                },
            };
            let value = status_value(Uuid::new_v4(), &state, None);
            if status == Unconfirmed {
                assert_eq!(
                    value["next_action"],
                    "Inspect the existing execution; the next explicit Wiki operation checks the previous result"
                );
            } else {
                assert!(value.get("next_action").is_none(), "{status:?}");
            }
        }
    }

    #[tokio::test]
    async fn wiki_result_requires_publication_and_settled_reconciliation_not_agent_success() {
        let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        db::run_migrations(&pool).await.unwrap();
        let repo = Uuid::new_v4();
        let run = Uuid::new_v4();
        let mut state = DocumentationState {
            active_run_id: Some(run),
            active_source_commit: Some("a".repeat(40)),
            ..DocumentationState::defaults_for_branch(Some("main".into()))
        };
        db::models::repository_wiki::save_state(&pool, repo, &state)
            .await
            .unwrap();
        let read = |result: Option<WorkspaceExecutionResult>| {
            let pool = pool.clone();
            async move {
                execution_evidence(&pool, repo, run, AgentRunStatus::Succeeded, result.as_ref())
                    .await
                    .unwrap()
            }
        };
        let pending = read(None).await;
        assert_eq!(pending["wiki_complete"], false);
        assert_eq!(
            pending["next_action"],
            "Inspect the existing execution. If its writer stopped, an explicit Sync checks its outcome before accepting a retry"
        );
        // A publication journal is intent, not proof that the target was committed.
        db::models::repository_wiki::save_publication(
            &pool,
            repo,
            &WikiPublication {
                quality_warnings: Vec::new(),
                run_id: run,
                source_commit: "a".repeat(40),
                target_branch: "main".into(),
                maintenance_commit: Some("b".repeat(40)),
                no_op: false,
            },
        )
        .await
        .unwrap();
        let mut result = WorkspaceExecutionResult {
            status: WorkspaceExecutionTerminalStatus::Failed,
            completed_at: chrono::Utc::now(),
            error: Some(
                "Integrated source advanced before Wiki publication; /private/secret".into(),
            ),
            wiki_commit: None,
            no_op: false,
        };
        openwiki::record_reconciliation_result(
            &pool,
            repo,
            &mut state,
            Err(anyhow::anyhow!(
                "Integrated source advanced before Wiki publication"
            )),
        )
        .await
        .unwrap();
        let failed_result = result.clone();
        let failed = read(Some(result.clone())).await;
        assert_eq!(failed["wiki_complete"], false);
        assert_eq!(
            failed["next_action"],
            "Inspect the retained failure and refresh get_wiki_status."
        );
        assert_eq!(failed["error_code"], "source_validation_failed");
        assert!(!failed.to_string().contains("/private/secret"));
        // A later legitimate retry gets a new run; the old run remains failed.
        let retry = Uuid::new_v4();
        state.active_run_id = Some(retry);
        state.active_source_commit = Some("c".repeat(40));
        db::models::repository_wiki::save_state(&pool, repo, &state)
            .await
            .unwrap();
        db::models::repository_wiki::save_publication(
            &pool,
            repo,
            &WikiPublication {
                quality_warnings: Vec::new(),
                run_id: retry,
                source_commit: "c".repeat(40),
                target_branch: "main".into(),
                maintenance_commit: None,
                no_op: true,
            },
        )
        .await
        .unwrap();
        result.status = WorkspaceExecutionTerminalStatus::Succeeded;
        result.error = None;
        result.wiki_commit = Some("c".repeat(40));
        result.no_op = true;
        assert_eq!(
            execution_evidence(&pool, repo, retry, AgentRunStatus::Succeeded, Some(&result))
                .await
                .unwrap()["wiki_complete"],
            false
        );
        openwiki::record_reconciliation_result(
            &pool,
            repo,
            &mut state,
            Ok((Some("c".repeat(40)), true)),
        )
        .await
        .unwrap();
        let complete =
            execution_evidence(&pool, repo, retry, AgentRunStatus::Succeeded, Some(&result))
                .await
                .unwrap();
        assert_eq!(complete["wiki_complete"], true);
        assert!(complete.get("next_action").is_none());
        let original = read(Some(failed_result)).await;
        assert_eq!(original["wiki_complete"], false);
        assert_eq!(original["reconciliation_status"], "failed");
        assert_eq!(
            execution_evidence(&pool, repo, retry, AgentRunStatus::Failed, Some(&result))
                .await
                .unwrap()["wiki_complete"],
            false
        );
        assert_eq!(
            execution_evidence(
                &pool,
                repo,
                Uuid::new_v4(),
                AgentRunStatus::Succeeded,
                Some(&result)
            )
            .await
            .unwrap()["wiki_complete"],
            false
        );
    }
}
